//! Сброс долгой памяти дрейфа на старте RAW-сцены ([`VideoStabilizer::reset_drift_memory`], решения E98, E99).
//!
//! Что доказывают тесты — по наблюдаемому выходу, а не по вызову:
//! * кадры сцены выходят ТОЧНО так же, как у свежего стабилизатора, которому подали только кадры сцены (порт);
//! * без сброса они выходят иначе (тест различает, а не проходит сам собой);
//! * кадры до сцены, уже стоящие в очереди `look-ahead`, не потеряны и выходят без изменений (рывка в выходе нет);
//! * ориентация ролика и её заморозка на запись остаются.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use std::collections::BTreeMap;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    HorizonLevelingCropPolicy, StabilizedFrame, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput,
    VideoOrientationHint, VideoStabilizer,
};

use common::{GyroFeeder, HandheldShot, main_camera_geometry, synthesize_gyro};

const READOUT_SKEW_MS: u64 = 8;
/// Глубина очереди `look-ahead`: столько кадров до сцены стоит в очереди в момент старта.
const LOOK_AHEAD_FRAMES: usize = 8;
/// Первый кадр сцены: к нему рывок (кадры 60..66) давно кончился, а память ограничителя и автозума осталась.
const SCENE_START_FRAME: u64 = 130;
const TOTAL_FRAMES: u64 = 260;

fn config() -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Action,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response: PanResponseCurve::LockedHold,
        },
        horizon_behavior: HorizonBehavior::Disabled,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

/// Рывок на `40°` за `0.1 с` на `1.0 с`: ограничитель набирает смещение, автозум поднимается и сам не уходит.
fn flick_gyro() -> Vec<shell_contract::motion::GyroSample> {
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    synthesize_gyro(5_000_000_000, |t_s| {
        if (1.0..1.1).contains(&t_s) {
            [flick_rate, flick_rate, 0.0]
        } else {
            [0.0, 0.0, 0.0]
        }
    })
}

fn shot(gyro: &[shell_contract::motion::GyroSample]) -> HandheldShot<'_> {
    HandheldShot {
        gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [0.0, 1.0, 0.0],
    }
}

/// Подаёт кадр `frame_id` как продукт: сначала гироскоп до «высокой воды» кадра, затем сам кадр.
fn push(
    stabilizer: &mut VideoStabilizer,
    feeder: &mut GyroFeeder<'_>,
    shot: &HandheldShot<'_>,
    frame_id: u64,
) -> StabilizerOutput {
    feeder.feed_until(stabilizer, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
    stabilizer.push_frame(
        shot.input_with_readout(frame_id, READOUT_SKEW_MS),
        Some(shot.gravity(frame_id)),
    )
}

/// Выданные кадры по номеру кадра. Деградация и проход без очереди в этих сценариях — ошибка теста.
type Outputs = BTreeMap<u64, StabilizedFrame>;

fn note_output(outputs: &mut Outputs, output: StabilizerOutput) {
    match output {
        StabilizerOutput::Buffering { .. } => {}
        StabilizerOutput::Ready(frame) => {
            outputs.insert(frame.frame_id, frame);
        }
        other => panic!("неожиданный выход стабилизатора: {other:?}"),
    }
}

/// Стабилизатор телефона: все кадры подряд; перед кадром `reset_before` (если задан) вызван `reset_drift_memory`.
/// Хвост очереди допивается `flush`, чтобы ни один кадр не остался внутри.
fn run_phone(shot: &HandheldShot<'_>, reset_before: Option<u64>) -> Outputs {
    let mut stabilizer = VideoStabilizer::new(config());
    let mut feeder = GyroFeeder::new(shot.gyro);
    let mut outputs = Outputs::new();
    for frame_id in 0..TOTAL_FRAMES {
        if reset_before == Some(frame_id) {
            stabilizer.reset_drift_memory();
        }
        note_output(&mut outputs, push(&mut stabilizer, &mut feeder, shot, frame_id));
    }
    for output in stabilizer.flush() {
        note_output(&mut outputs, output);
    }
    outputs
}

/// Стабилизатор порта: свежий, ему подают только кадры сцены (с `first_frame` до конца).
fn run_port(shot: &HandheldShot<'_>, first_frame: u64) -> Outputs {
    let mut stabilizer = VideoStabilizer::new(config());
    let mut feeder = GyroFeeder::new(shot.gyro);
    let mut outputs = Outputs::new();
    for frame_id in first_frame..TOTAL_FRAMES {
        note_output(&mut outputs, push(&mut stabilizer, &mut feeder, shot, frame_id));
    }
    for output in stabilizer.flush() {
        note_output(&mut outputs, output);
    }
    outputs
}

/// Кадры не раньше `from` — часть выхода, относящаяся к сцене.
fn scene_part(outputs: &Outputs, from: u64) -> Vec<&StabilizedFrame> {
    outputs.range(from..).map(|(_, frame)| frame).collect()
}

#[test]
fn memory_before_the_flick_really_is_dirty_at_scene_start() {
    // Предусловие остальных тестов: без этого «сброс» нечему было бы менять.
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let mut stabilizer = VideoStabilizer::new(config());
    let mut feeder = GyroFeeder::new(shot.gyro);
    for frame_id in 0..SCENE_START_FRAME {
        let _ = push(&mut stabilizer, &mut feeder, &shot, frame_id);
    }
    let memory = stabilizer.long_memory();
    let fresh = VideoStabilizer::new(config()).long_memory();
    assert_ne!(
        memory.limiter, fresh.limiter,
        "после рывка у ограничителя есть смещение"
    );
    assert!(memory.auto_zoom.current_zoom > 1.0, "после рывка автозум поднят");
}

#[test]
fn scene_frames_come_out_exactly_like_a_fresh_stabilizer_fed_only_scene_frames() {
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let phone = run_phone(&shot, Some(SCENE_START_FRAME));
    let port = run_port(&shot, SCENE_START_FRAME);

    let phone_scene = scene_part(&phone, SCENE_START_FRAME);
    let port_scene = scene_part(&port, SCENE_START_FRAME);
    assert_eq!(
        phone_scene.len(),
        usize::try_from(TOTAL_FRAMES - SCENE_START_FRAME).unwrap(),
        "ни один кадр сцены не потерян"
    );
    assert_eq!(phone_scene.len(), port_scene.len());
    for (phone_frame, port_frame) in phone_scene.iter().zip(&port_scene) {
        assert_eq!(
            phone_frame, port_frame,
            "кадр {} сцены у телефона и у порта разошёлся",
            phone_frame.frame_id
        );
    }
}

#[test]
fn without_the_reset_the_same_scene_frames_come_out_differently() {
    // Контроль: тест выше различает. Без сброса первый же кадр сцены несёт смещение ограничителя и автозум рывка.
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let without_reset = run_phone(&shot, None);
    let port = run_port(&shot, SCENE_START_FRAME);
    assert_ne!(
        without_reset.get(&SCENE_START_FRAME),
        port.get(&SCENE_START_FRAME),
        "без сброса первый кадр сцены не совпадает с портом"
    );
}

#[test]
fn frames_queued_before_the_scene_are_not_lost_and_come_out_unchanged() {
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let with_reset = run_phone(&shot, Some(SCENE_START_FRAME));
    let without_reset = run_phone(&shot, None);

    // Те же кадры на выходе, ни одного лишнего и ни одного потерянного.
    let ids = |outputs: &Outputs| outputs.keys().copied().collect::<Vec<_>>();
    assert_eq!(ids(&with_reset), ids(&without_reset));
    // Кадры до сцены (в том числе стоявшие в очереди в момент сброса) выходят с прежней сеткой и прежними фактами.
    for frame_id in 0..SCENE_START_FRAME {
        assert_eq!(
            with_reset.get(&frame_id),
            without_reset.get(&frame_id),
            "кадр {frame_id} до сцены изменился от сброса"
        );
    }
}

#[test]
fn the_queue_depth_and_the_orientation_lock_survive_the_reset() {
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let mut stabilizer = VideoStabilizer::new(config());
    let mut feeder = GyroFeeder::new(shot.gyro);
    stabilizer.freeze_orientation_for_recording(VideoOrientationHint::Portrait90);
    for frame_id in 0..SCENE_START_FRAME {
        let _ = push(&mut stabilizer, &mut feeder, &shot, frame_id);
    }
    let queued_before = stabilizer.pending_look_ahead_count();
    let orientation_before = stabilizer.orientation();
    assert_eq!(queued_before, LOOK_AHEAD_FRAMES, "очередь полна");
    assert!(stabilizer.is_orientation_frozen());

    stabilizer.reset_drift_memory();

    assert_eq!(stabilizer.pending_look_ahead_count(), queued_before);
    assert!(stabilizer.is_orientation_frozen(), "заморозка на запись осталась");
    assert_eq!(stabilizer.orientation(), orientation_before);
    assert_eq!(
        stabilizer.orientation(),
        VideoOrientationHint::Portrait90,
        "ориентация файла — та, что заморожена на запись"
    );
    // Допив очереди отдаёт ровно те кадры, что стояли в ней до сброса.
    let flushed = stabilizer.flush();
    assert_eq!(flushed.len(), queued_before);
}

/// Подаёт кадры с `first_frame`, пока кадр `target` не выйдет из очереди; возвращает долгую память в этот момент.
fn memory_when_frame_comes_out(
    stabilizer: &mut VideoStabilizer,
    feeder: &mut GyroFeeder<'_>,
    shot: &HandheldShot<'_>,
    first_frame: u64,
    target: u64,
) -> video_stabilization::StabilizerLongMemory {
    for frame_id in first_frame..TOTAL_FRAMES {
        let output = push(stabilizer, feeder, shot, frame_id);
        if matches!(&output, StabilizerOutput::Ready(frame) if frame.frame_id == target) {
            return stabilizer.long_memory();
        }
    }
    panic!("кадр {target} не вышел из очереди");
}

#[test]
fn the_long_memory_is_empty_once_the_first_scene_frame_is_out() {
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let mut phone = VideoStabilizer::new(config());
    let mut phone_feeder = GyroFeeder::new(shot.gyro);
    for frame_id in 0..SCENE_START_FRAME {
        let _ = push(&mut phone, &mut phone_feeder, &shot, frame_id);
    }
    let dirty = phone.long_memory();
    phone.reset_drift_memory();

    // Сразу после вызова: то, что читает подача (вертикаль, время прошлого кадра), уже пусто; то, что читает выдача,
    // ещё прежнее — кадры до сцены, стоящие в очереди, выходят с ним.
    let immediately = phone.long_memory();
    assert_eq!(immediately.horizon.world_up_in_device, None);
    assert_eq!(immediately.last_frame_center_ns, None);
    assert_eq!(immediately.limiter, dirty.limiter);
    assert_eq!(immediately.auto_zoom, dirty.auto_zoom);

    // Когда первый кадр сцены вышел из очереди, память телефона — та же, что у порта в тот же момент.
    let phone_memory = memory_when_frame_comes_out(
        &mut phone,
        &mut phone_feeder,
        &shot,
        SCENE_START_FRAME,
        SCENE_START_FRAME,
    );
    let mut port = VideoStabilizer::new(config());
    let mut port_feeder = GyroFeeder::new(shot.gyro);
    let port_memory =
        memory_when_frame_comes_out(&mut port, &mut port_feeder, &shot, SCENE_START_FRAME, SCENE_START_FRAME);
    assert_ne!(phone_memory.limiter, dirty.limiter, "смещение рывка не пережило сброс");
    // Смещения ограничителя — долгая память — пусты, как у порта. Абсолютная поза последнего кадра (`last_frame`) в
    // сравнение не входит: это интеграл гироскопа с запуска стабилизатора, у телефона он включает рывок до сцены, и
    // это не память дрейфа; сравнивается лишь момент последнего кадра.
    assert_eq!(
        phone_memory.limiter.swing_offset_rad,
        port_memory.limiter.swing_offset_rad
    );
    assert_eq!(
        phone_memory.limiter.roll_offset_rad,
        port_memory.limiter.roll_offset_rad
    );
    assert_eq!(
        phone_memory.limiter.last_frame.map(|last| last.time_ns),
        port_memory.limiter.last_frame.map(|last| last.time_ns)
    );
    assert_eq!(phone_memory.auto_zoom, port_memory.auto_zoom);
    assert_eq!(phone_memory.horizon, port_memory.horizon);
    assert_eq!(phone_memory.horizon_engagement, port_memory.horizon_engagement);
    assert_eq!(phone_memory.ois, port_memory.ois);
}

/// Допуск на машинный шум в `f64`-величинах кадра, не доходящих до шейдера (радианы / безразмерные доли).
const POSE_ROUNDING_TOLERANCE: f64 = 1e-12;

/// Кадры телефона и порта на движущейся сцене совпадают в том, что видит шейдер и журнал: сетка варпа (`f32`) побитно,
/// все признаки и счётчики побитно. Отличаются только `f64`-величины, выведенные из абсолютной позы: у телефона поза
/// несёт рывок до сцены, у порта начинается с единицы, и произведение кватернионов округляется по-разному
/// (порядок `1e-16`; в сетке `f32` это не видно). Это не память дрейфа: сброс её уже обнулил (см. соседние тесты).
fn assert_same_output_up_to_pose_rounding(phone: &StabilizedFrame, port: &StabilizedFrame) {
    let frame = phone.frame_id;
    assert_eq!(phone.frame_id, port.frame_id);
    assert_eq!(phone.stream, port.stream, "кадр {frame}");
    assert_eq!(
        phone.warp_grid, port.warp_grid,
        "кадр {frame}: сетка варпа, что уходит в шейдер, побитно"
    );
    assert_eq!(phone.horizon.behavior(), port.horizon.behavior(), "кадр {frame}");
    assert_eq!(phone.horizon.reference(), port.horizon.reference(), "кадр {frame}");
    assert_eq!(
        phone.horizon.camera_roll_rad().is_some(),
        port.horizon.camera_roll_rad().is_some(),
        "кадр {frame}"
    );
    assert!(
        (phone.horizon.applied_roll_rad() - port.horizon.applied_roll_rad()).abs() <= POSE_ROUNDING_TOLERANCE
            && (phone.horizon.leveling_roll_rad() - port.horizon.leveling_roll_rad()).abs() <= POSE_ROUNDING_TOLERANCE,
        "кадр {frame}: крен горизонта"
    );
    let (phone_facts, port_facts) = (&phone.facts, &port.facts);
    assert_eq!(phone_facts.auto_zoom, port_facts.auto_zoom, "кадр {frame}");
    assert_eq!(phone_facts.crop_scale, port_facts.crop_scale, "кадр {frame}");
    assert_eq!(phone_facts.clamped, port_facts.clamped, "кадр {frame}");
    assert_eq!(
        phone_facts.grid_boundary_flag, port_facts.grid_boundary_flag,
        "кадр {frame}"
    );
    assert_eq!(phone_facts.processing_rect, port_facts.processing_rect, "кадр {frame}");
    assert_eq!(phone_facts.grid_source, port_facts.grid_source, "кадр {frame}");
    assert_eq!(phone_facts.look_ahead, port_facts.look_ahead, "кадр {frame}");
    for axis in 0..3 {
        assert!(
            (phone_facts.limiter_offsets_rad[axis] - port_facts.limiter_offsets_rad[axis]).abs()
                <= POSE_ROUNDING_TOLERANCE,
            "кадр {frame}: смещение ограничителя по оси {axis}"
        );
        assert!(
            (phone_facts.correction_rad()[axis] - port_facts.correction_rad()[axis]).abs() <= POSE_ROUNDING_TOLERANCE,
            "кадр {frame}: поправка по оси {axis}"
        );
    }
    assert!(
        (phone.local_angular_speed_rad_s - port.local_angular_speed_rad_s).abs() <= POSE_ROUNDING_TOLERANCE,
        "кадр {frame}: угловая скорость"
    );
}

/// Рывок до сцены (на `1.0 с`) и ДВИЖЕНИЕ ВНУТРИ сцены (кадр сцены 130 — это `2.17 с`): второй рывок по другим осям
/// (`2.6 с`) и долгая панорама (`3.2..4.2 с`), от которых ограничитель снова упирается в край. На телефоне поза в начале
/// сцены никогда не единичная: рывок до сцены её увёл; у порта она единичная.
fn moving_scene_gyro() -> Vec<shell_contract::motion::GyroSample> {
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    let second_flick_rate = 35.0_f64.to_radians() / 0.1;
    let pan_rate = 0.9;
    synthesize_gyro(5_000_000_000, |t_s| {
        if (1.0..1.1).contains(&t_s) {
            [flick_rate, flick_rate, 0.0]
        } else if (2.6..2.7).contains(&t_s) {
            [0.0, -second_flick_rate, 0.5 * second_flick_rate]
        } else if (3.2..4.2).contains(&t_s) {
            [0.0, 0.0, pan_rate]
        } else {
            [0.0, 0.0, 0.0]
        }
    })
}

#[test]
fn scene_frames_still_come_out_exactly_like_a_fresh_stabilizer_when_the_scene_itself_moves_hard() {
    let gyro = moving_scene_gyro();
    let shot = shot(&gyro);
    let phone = run_phone(&shot, Some(SCENE_START_FRAME));
    let port = run_port(&shot, SCENE_START_FRAME);
    let without_reset = run_phone(&shot, None);

    let phone_scene = scene_part(&phone, SCENE_START_FRAME);
    let port_scene = scene_part(&port, SCENE_START_FRAME);
    assert_eq!(phone_scene.len(), port_scene.len());
    // Осмысленность: движение сцены действительно упирает ограничитель в край (выход меняется от кадра к кадру) и
    // без сброса телефон от порта отличается.
    let distinct_grids = port_scene
        .iter()
        .map(|frame| format!("{:?}", frame.warp_grid))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    assert!(distinct_grids > 20, "сцена движется: {distinct_grids} разных сеток");
    assert!(
        port_scene.iter().any(
            |frame| frame.facts.limiter_offsets_rad.iter().any(|offset| offset.abs() > 1e-3) || frame.facts.clamped
        ),
        "движение сцены доходит до упора ограничителя: иначе тест не проверил бы его память"
    );
    assert_ne!(
        scene_part(&without_reset, SCENE_START_FRAME),
        port_scene,
        "без сброса телефон расходится с портом и на движущейся сцене"
    );
    for (phone_frame, port_frame) in phone_scene.iter().zip(&port_scene) {
        assert_same_output_up_to_pose_rounding(phone_frame, port_frame);
    }
}
