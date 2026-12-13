//! Повтор с середины (решение FR31, допуск E28): стабилизатор, начатый с середины съёмки и получивший
//! долгую память из прогона телефона, обязан дать те же выходные кадры, что и непрерывный прогон. Без
//! памяти — расходиться, иначе тест ничего не доказывает.

#![cfg(feature = "replay")]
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
use video_stabilization::orientation::OrientationLockMemory;
use video_stabilization::{
    HorizonLevelingCropPolicy, LongMemoryWords, StabilizationDegradedReason, StabilizerConfig, StabilizerConfigSpec,
    StabilizerLongMemory, StabilizerOutput, VideoStabilizer,
};

use common::{GyroFeeder, HandheldShot, main_camera_geometry, synthesize_gyro};

/// Глубина окна `look-ahead` для `Action`/`Horizon` при `60` кадр/с (бюджет `133 мс`).
const LOOK_AHEAD_FRAMES: usize = 8;
/// Перекос затвора кадров, мс: rolling shutter входит в сетку, поэтому его память тоже проверяется.
const READOUT_SKEW_MS: u64 = 8;
/// Длина съёмки: 10 с при 60 кадр/с.
const FRAMES: u64 = 600;
/// Кадр, с которого начинает повтор (5-я секунда).
const REPLAY_START_FRAME: u64 = 300;
/// Сколько кадров после старта повтора короткие окна фильтра ещё неполны: прошлое окна `0.6 с` (`36` кадров)
/// плюс запас на базу оценки скорости проводки (`0.5 с`) и глубину очереди.
const WARM_UP_FRAMES: u64 = 48;
/// Допуск на выбранный узел сетки, пиксели источника: при одинаковых входах и одинаковой памяти числа
/// совпадают бит в бит (одна машина, одни и те же математические функции); `1e-4` px — меньше одного шага
/// `f32` в `uv` на сенсоре `4096 px` (`≈ 2.4e-4 px` у `u > 0.5`), то есть любое расхождение в вычислениях видно.
const NODE_TOLERANCE_PX: f64 = 1e-4;

fn config(mode: StabilizationMode, behavior: HorizonBehavior) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response: PanResponseCurve::LockedHold,
        },
        horizon_behavior: behavior,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

/// «Ручная» съёмка с упорами: дрожь рук `~0.7°` на `4–6 Гц` и резкие рывки на `40°` за `0.1 с`
/// (в `1.0, 3.4, 6.8, 8.5 с`) с неподвижностью между ними. Рывок выводит поправку за запас сенсора, ограничитель
/// набирает смещение, а на неподвижной руке оно не возвращается к центру — это и есть долгая память.
fn handheld_with_flicks() -> Vec<shell_contract::motion::GyroSample> {
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    let jitter = 0.7_f64.to_radians();
    let (fx, fy) = (std::f64::consts::TAU * 6.0, std::f64::consts::TAU * 4.3);
    let flicks = [(1.0, 1.0), (3.4, -1.0), (6.8, 1.0), (8.5, -1.0)];
    synthesize_gyro(10_500_000_000, |t_s| {
        let in_flick = flicks.iter().find(|(start, _)| (*start..*start + 0.1).contains(&t_s));
        let (flick_x, flick_y) = in_flick.map_or((0.0, 0.0), |(_, sign)| (sign * flick_rate, sign * 0.7 * flick_rate));
        [
            jitter * fx * (fx * t_s).cos() + flick_x,
            jitter * fy * (fy * t_s).cos() + flick_y,
            0.0,
        ]
    })
}

/// Выход кадра: сетка, упор и итог (`ready` / `degraded`) — то, что сравнивается между прогонами.
#[derive(Debug, Clone, PartialEq)]
struct FrameResult {
    sensor_uv: Vec<[f32; 2]>,
    clamped: bool,
    outcome: &'static str,
    limiter: [f64; 3],
}

fn outcome_of(output: &StabilizerOutput) -> Option<(u64, FrameResult)> {
    let (frame, outcome) = match output {
        StabilizerOutput::Buffering { .. } => return None,
        StabilizerOutput::Ready(frame) => (frame, "ready"),
        StabilizerOutput::Passthrough(frame) => (frame, "passthrough"),
        StabilizerOutput::Degraded { frame, reason } => {
            let StabilizationDegradedReason::GyroUnavailable(_) = reason;
            (frame, "degraded")
        }
    };
    Some((
        frame.frame_id,
        FrameResult {
            sensor_uv: frame.warp_grid.sensor_uv().to_vec(),
            clamped: frame.facts.clamped,
            outcome,
            limiter: frame.facts.limiter_offsets_rad,
        },
    ))
}

/// Непрерывный прогон `A`: результаты по номеру кадра и долгая память после каждого вызова — в виде слов,
/// как её хранил бы журнал.
fn run_continuous(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
) -> (BTreeMap<u64, FrameResult>, Vec<LongMemoryWords>) {
    let mut stabilizer = VideoStabilizer::new(config);
    let mut feeder = GyroFeeder::new(shot.gyro);
    let mut results = BTreeMap::new();
    let mut memories = Vec::new();
    for frame_id in 0..FRAMES {
        feeder.feed_until(&mut stabilizer, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
        let output = stabilizer.push_frame(
            shot.input_with_readout(frame_id, READOUT_SKEW_MS),
            Some(shot.gravity(frame_id)),
        );
        results.extend(outcome_of(&output));
        memories.push(stabilizer.long_memory().to_words());
    }
    for output in stabilizer.flush() {
        results.extend(outcome_of(&output));
    }
    (results, memories)
}

/// Читает память из слов журнала.
fn decode(words: &LongMemoryWords) -> StabilizerLongMemory {
    StabilizerLongMemory::from_words(words.layout_version, &words.words).expect("слова журнала допустимы")
}

/// Что делать с долгой памятью повтора.
#[derive(Clone, Copy)]
enum MemoryPolicy<'a> {
    /// Ничего не восстанавливать: повтор начинает с пустой памяти.
    None,
    /// Восстанавливать память прогона `A` из слов, предварительно изменив её (для проверки, что часть
    /// памяти нужна).
    Restore(&'a [LongMemoryWords], fn(StabilizerLongMemory) -> StabilizerLongMemory),
}

/// Память без изменений.
fn unchanged(memory: StabilizerLongMemory) -> StabilizerLongMemory {
    memory
}

/// Повтор `B` с кадра `REPLAY_START_FRAME` с холодного старта: свежий стабилизатор получает только то, что
/// журнал дал бы с этого кадра, — отсчёты гироскопа выше «высокой воды» предыдущего кадра и сами кадры.
/// При [`MemoryPolicy::Restore`] после каждого вызова до конца прогрева стабилизатору возвращается память
/// прогона `A` после того же кадра; дальше повтор идёт сам.
fn run_replay(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    memory_policy: MemoryPolicy<'_>,
) -> BTreeMap<u64, FrameResult> {
    let mut stabilizer = VideoStabilizer::new(config);
    let high_water_before_start_ns = shot.gyro_high_water_ns(REPLAY_START_FRAME - 1, READOUT_SKEW_MS);
    let mut feeder = GyroFeeder::starting_at(shot.gyro, high_water_before_start_ns + 1);

    let restore_through = REPLAY_START_FRAME + WARM_UP_FRAMES + LOOK_AHEAD_FRAMES as u64;
    let mut results = BTreeMap::new();
    for frame_id in REPLAY_START_FRAME..FRAMES {
        feeder.feed_until(&mut stabilizer, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
        let output = stabilizer.push_frame(
            shot.input_with_readout(frame_id, READOUT_SKEW_MS),
            Some(shot.gravity(frame_id)),
        );
        results.extend(outcome_of(&output));
        if let MemoryPolicy::Restore(memories, transform) = memory_policy
            && frame_id <= restore_through
        {
            stabilizer.restore_long_memory(&transform(decode(&memories[frame_id as usize])));
        }
    }
    for output in stabilizer.flush() {
        results.extend(outcome_of(&output));
    }
    results
}

/// Наибольшее расхождение узлов сетки между двумя результатами кадра, пиксели источника (`4096 × 3072`).
fn largest_node_difference_px(left: &FrameResult, right: &FrameResult) -> f64 {
    left.sensor_uv
        .iter()
        .zip(&right.sensor_uv)
        .map(|(a, b)| {
            (f64::from(a[0] - b[0]) * 4096.0)
                .abs()
                .max((f64::from(a[1] - b[1]) * 3072.0).abs())
        })
        .fold(0.0, f64::max)
}

fn shot(gyro: &[shell_contract::motion::GyroSample], initial_up_in_device: [f64; 3]) -> HandheldShot<'_> {
    HandheldShot {
        gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device,
    }
}

/// Сравнимые кадры: после прогрева коротких окон.
fn compared_frames() -> std::ops::Range<u64> {
    (REPLAY_START_FRAME + WARM_UP_FRAMES)..FRAMES
}

/// Наибольшее расхождение узлов сетки между прогонами на сравнимых кадрах и число кадров, где у `A` и `B`
/// различаются итог или упор.
fn compare_to_continuous(continuous: &BTreeMap<u64, FrameResult>, replay: &BTreeMap<u64, FrameResult>) -> (f64, usize) {
    let mut worst_px = 0.0_f64;
    let mut flag_mismatches = 0;
    for frame_id in compared_frames() {
        let (reference, repeated) = (&continuous[&frame_id], &replay[&frame_id]);
        worst_px = worst_px.max(largest_node_difference_px(reference, repeated));
        if reference.clamped != repeated.clamped || reference.outcome != repeated.outcome {
            flag_mismatches += 1;
        }
    }
    (worst_px, flag_mismatches)
}

#[test]
fn replay_from_the_middle_with_restored_memory_matches_the_continuous_run() {
    let gyro = handheld_with_flicks();
    let shot = shot(&gyro, [0.0, 1.0, 0.0]);
    let config = config(StabilizationMode::Action, HorizonBehavior::Disabled);
    let (continuous, memories) = run_continuous(&shot, config);

    // Сценарий обязан нести настоящую долгую память: на старте повтора ограничитель уже держит смещение
    // после упора, а на сравнимых кадрах стабилизатор упирается в край.
    let held = decode(&memories[(REPLAY_START_FRAME - 1) as usize])
        .limiter
        .swing_offset_rad;
    assert!(
        held[0].hypot(held[1]) > 0.01,
        "к старту повтора нет смещения ограничителя: {held:?}"
    );
    let clamped_compared = compared_frames()
        .filter(|frame_id| continuous[frame_id].clamped)
        .count();
    assert!(
        clamped_compared > 50,
        "на сравнимых кадрах мало упоров: {clamped_compared}"
    );

    let replay = run_replay(&shot, config, MemoryPolicy::Restore(&memories, unchanged));
    let (worst_px, flag_mismatches) = compare_to_continuous(&continuous, &replay);
    assert!(
        worst_px <= NODE_TOLERANCE_PX,
        "повтор с памятью разошёлся с прогоном телефона: {worst_px} px"
    );
    assert_eq!(
        flag_mismatches, 0,
        "итог или упор повтора не совпали с прогоном телефона"
    );
    assert!(compared_frames().all(|frame_id| replay[&frame_id].outcome == "ready"));
}

#[test]
fn replay_without_restored_memory_visibly_diverges() {
    // Контроль к предыдущему тесту: тот же повтор без памяти расходится заметно (десятки пикселей), иначе
    // совпадение с памятью ничего не доказывало бы.
    let gyro = handheld_with_flicks();
    let shot = shot(&gyro, [0.0, 1.0, 0.0]);
    let config = config(StabilizationMode::Action, HorizonBehavior::Disabled);
    let (continuous, _) = run_continuous(&shot, config);

    let replay = run_replay(&shot, config, MemoryPolicy::None);
    let (worst_px, _) = compare_to_continuous(&continuous, &replay);
    assert!(worst_px > 20.0, "повтор без памяти почти не разошёлся: {worst_px} px");
}

#[test]
fn horizon_mode_replay_with_restored_memory_matches_too() {
    // Режим `Horizon` с наклоном телефона `15°`: к долгой памяти добавляются вертикаль, плавное включение
    // горизонта и крен ограничителя.
    let tilt = 15.0_f64.to_radians();
    let gyro = handheld_with_flicks();
    let shot = shot(&gyro, [tilt.sin(), tilt.cos(), 0.0]);
    let config = config(StabilizationMode::Horizon, HorizonBehavior::Leveling);
    let (continuous, memories) = run_continuous(&shot, config);
    assert!(
        decode(&memories[(REPLAY_START_FRAME - 1) as usize])
            .horizon
            .world_up_in_device
            .is_some(),
        "к старту повтора вертикаль неизвестна"
    );

    let replay = run_replay(&shot, config, MemoryPolicy::Restore(&memories, unchanged));
    let (worst_px, flag_mismatches) = compare_to_continuous(&continuous, &replay);
    assert!(worst_px <= NODE_TOLERANCE_PX, "повтор расходится: {worst_px} px");
    assert_eq!(flag_mismatches, 0);

    let without = run_replay(&shot, config, MemoryPolicy::None);
    let (without_worst_px, _) = compare_to_continuous(&continuous, &without);
    assert!(
        without_worst_px > 20.0,
        "без памяти повтор почти не разошёлся: {without_worst_px} px"
    );
}

/// Часть долгой памяти, без которой повтор обязан разойтись.
fn assert_part_is_needed(label: &str, ablate: fn(StabilizerLongMemory) -> StabilizerLongMemory) {
    let gyro = handheld_with_flicks();
    let shot = shot(&gyro, [0.0, 1.0, 0.0]);
    let config = config(StabilizationMode::Action, HorizonBehavior::Disabled);
    let (continuous, memories) = run_continuous(&shot, config);
    let replay = run_replay(&shot, config, MemoryPolicy::Restore(&memories, ablate));
    let (worst_px, _) = compare_to_continuous(&continuous, &replay);
    assert!(
        worst_px > NODE_TOLERANCE_PX,
        "без части памяти «{label}» повтор не разошёлся ({worst_px} px): эта часть не нужна или сценарий её не задевает"
    );
}

#[test]
fn limiter_offsets_are_needed_for_the_replay() {
    assert_part_is_needed("смещения ограничителя", |mut memory| {
        memory.limiter.swing_offset_rad = [0.0, 0.0];
        memory.limiter.roll_offset_rad = 0.0;
        memory
    });
}

#[test]
fn planner_pose_is_needed_for_the_replay() {
    // Поза прошлого кадра ограничителя лежит в осях планировщика: без накопленной позы планировщика путь
    // картинки между кадрами выходит огромным, и возврат смещения к центру стирает его.
    assert_part_is_needed("поза планировщика", |mut memory| {
        memory.planner.current_pose = video_stabilization::rotation::UnitQuat::IDENTITY;
        memory
    });
}

#[test]
fn auto_zoom_is_needed_for_the_replay() {
    assert_part_is_needed("автозум", |mut memory| {
        memory.auto_zoom.current_zoom = 1.0;
        memory
    });
}

#[test]
fn restoring_a_snapshot_makes_the_stabilizer_report_exactly_that_snapshot() {
    // Прямая проверка полноты: снимок, возвращённый в свежий стабилизатор, читается обратно тем же числом в
    // каждом поле — в том числе в полях, которые повтор пересобирает сам (метки времени прошлых кадров).
    let gyro = handheld_with_flicks();
    let shot = shot(&gyro, [0.0, 1.0, 0.0]);
    let config = config(StabilizationMode::Horizon, HorizonBehavior::Leveling);
    let mut original = VideoStabilizer::new(config);
    let mut feeder = GyroFeeder::new(shot.gyro);
    for frame_id in 0..200 {
        feeder.feed_until(&mut original, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
        original.push_frame(
            shot.input_with_readout(frame_id, READOUT_SKEW_MS),
            Some(shot.gravity(frame_id)),
        );
    }
    // Ориентация: идущий переезд «верха» и затем заморозка на запись попадают в память вместе.
    original.set_live_orientation(video_stabilization::VideoOrientationHint::Portrait90);
    for frame_id in 200..204 {
        feeder.feed_until(&mut original, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
        original.push_frame(
            shot.input_with_readout(frame_id, READOUT_SKEW_MS),
            Some(shot.gravity(frame_id)),
        );
    }
    let in_transition = original.long_memory();
    assert!(
        in_transition.orientation.transition.is_some(),
        "после поворота телефона идёт переезд «верха»"
    );
    original.freeze_orientation_for_recording(video_stabilization::VideoOrientationHint::ReverseLandscape180);
    let frozen = original.long_memory();

    for memory in [in_transition, frozen] {
        let mut fresh = VideoStabilizer::new(config);
        fresh.restore_long_memory(&memory);
        assert_eq!(fresh.long_memory(), memory);
        assert_eq!(fresh.orientation(), memory.orientation.target);
        assert_eq!(fresh.config().orientation_hint(), memory.orientation.target);
        assert_eq!(
            fresh.is_orientation_frozen(),
            memory.orientation.lock == OrientationLockMemory::FrozenForRecording
        );
    }
    assert_ne!(in_transition, frozen);
}
