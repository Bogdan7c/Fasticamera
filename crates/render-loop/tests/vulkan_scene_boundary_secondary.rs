//! Граница RAW-сцены для второй камеры режима `Dual-Cam` на настоящем `VulkanDisplayBackend` (RADV, headless),
//! sim-04, пакет P12 (E91, E99, FR87):
//!
//! * единственная память пути второй камеры — удержание белого (полоса нечувствительности без срока давности): после
//!   границы картинка второй камеры (вклейка PiP) побитно равна картинке свежего старта на тех же кадрах, а без
//!   границы отличается (контроль: удержание меняет пиксели);
//! * событие сброса второй камеры приходит отдельно от события основной, называет её кадр и владельца, а журнал
//!   пишет `memory_reset` с потоком;
//! * нет второй камеры или её поток кончился до границы — основная работает как раньше, события второй нет;
//! * вторая камера доставила кадры сцены раньше, чем основная приняла кадр границы, — это названо в событии.
//!
//! Вторая камера подаёт подсказки HAL с усилениями баланса белого: до сцены белая `W0`, в сцене `W1` внутри полосы
//! нечувствительности. Удержание держит `W0` без сброса, а после сброса берёт `W1` как есть.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod dual_cam_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};

use ash::vk;
use camera_contract::frame_passport::{CaptureColorHints, ColorCorrectionGains};
use camera_contract::geometry::SensorOrientation;
use dual_cam_rig::pair_stand::{DualRig, FRONT_PHASE_LEAD_NS, PERIOD_30_NS, rear_plus_front, spec_30};
use dual_cam_rig::{DualCamHeadlessSink, DualCamSinkLog, RecordedEncoderPip};
use flight_journal_rig::{JournalFile, JournalProbe};
use gpu_vulkan::compositor::{BackgroundColor, CompositeViewOptions, LogicalRect};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::offscreen::{OffscreenTarget, Rgba8Image};
use gpu_vulkan::pip_compositor::{PipCompositeRequest, PipCompositor};
use gpu_vulkan::test_pattern::SurfaceTransform;
use isp_model::color::dng::DngColorProfile;
use isp_model::color::temperature::Kelvin;
use isp_model::color::white_point::{CctDuv, Duv, chromaticity_from_cct_duv};
use lens_flip_rig::{ENCODER_EXTENT, FRONT_SIZE, passport_for};
use render_loop::backend::DisplayBackend as _;
use render_loop::viewfinder::{
    DualCamArm, SceneMemoryOwner, SceneMemoryResetEvent, SceneRequestId, SceneSecondaryResetEvent,
    SecondaryResetTiming, VideoProbeCommand, VideoProbeCommandOutcome,
};
use render_loop::vulkan_backend::VIDEO_ENCODER_LANES;
use scene_estimation::white_source::phone::white_of_hints;
use video_path_rig::{START_AT_ANY_FRAME, arm_and_attach_sink};

/// Номер запроса границы в тестах.
const REQUEST: SceneRequestId = SceneRequestId(11);
/// Сколько периодов идёт до кадра границы основной камеры.
const PRE_SCENE_TICKS: usize = 5;
/// Номер кадра фронталки (он же номер периода), с которого её подсказки дают белую сцены `W1`: чётный, чтобы чётность
/// кадров синтетического источника у свежего прогона (его первый кадр — нулевой) совпадала с прогоном границы.
const SCENE_WHITE_FROM_FRONT_FRAME: usize = PRE_SCENE_TICKS + 1;
/// Сколько периодов сцены сравнивается (с первого кадра фронталки не раньше границы).
const SCENE_TICKS: usize = 6;
/// Полоса нечувствительности удержания белого второй камеры (`dual_cam/mod.rs`): 8 майред и 0,0025 по `Duv`.
const MIRED_DEADBAND: f64 = 8.0;
const DUV_DEADBAND: f64 = 0.0025;

/// Белая до сцены и в сцене: разница внутри полосы нечувствительности, но заметная на картинке.
const WHITE_BEFORE_SCENE: CctDuv = CctDuv {
    temperature: Kelvin(5000.0),
    duv: Duv(0.0),
};

fn white_in_scene() -> CctDuv {
    CctDuv {
        // 200 + 6 майред.
        temperature: Kelvin(1_000_000.0 / 206.0),
        duv: Duv(0.0015),
    }
}

/// Подсказки HAL фронталки, дающие белую `white` по её профилю цвета (усиления, обратные нейтрали камеры).
fn hints_for_white(white: CctDuv) -> CaptureColorHints {
    let passport = passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270);
    let profile = DngColorProfile::from_calibration_sets(&passport.color_calibration).expect("профиль цвета фронталки");
    let chromaticity = chromaticity_from_cct_duv(white).expect("белая");
    let neutral = profile.neutral_for_white(chromaticity).expect("нейтраль").values();
    let gain = |channel: f64| (1.0 / channel) as f32;
    CaptureColorHints {
        color_gains: Some(ColorCorrectionGains([gain(neutral[0]), 1.0, 1.0, gain(neutral[2])])),
        ..CaptureColorHints::default()
    }
}

fn front_hints_at(front_frame: usize, white_in_scene_from: usize) -> CaptureColorHints {
    hints_for_white(if front_frame >= white_in_scene_from {
        white_in_scene()
    } else {
        WHITE_BEFORE_SCENE
    })
}

/// Стенд сам должен быть честным: белые различимы, но удержание их не разделяет (иначе контроль ничего не доказывал бы,
/// а сброс не отличался бы от штатной работы удержания).
#[test]
fn the_two_stand_whites_are_inside_the_deadband_but_apart() {
    let passport = passport_for("1", FRONT_SIZE, SensorOrientation::Degrees270);
    let profile = DngColorProfile::from_calibration_sets(&passport.color_calibration).expect("профиль цвета");
    let before = white_of_hints(&hints_for_white(WHITE_BEFORE_SCENE), &profile).expect("белая до сцены");
    let in_scene = white_of_hints(&hints_for_white(white_in_scene()), &profile).expect("белая сцены");
    let mired_apart = (before.temperature.mired() - in_scene.temperature.mired()).abs();
    let duv_apart = (before.duv.0 - in_scene.duv.0).abs();
    assert!(mired_apart > 3.0, "белые должны различаться: {mired_apart} майред");
    assert!(mired_apart < MIRED_DEADBAND, "внутри полосы: {mired_apart} майред");
    assert!(duv_apart < DUV_DEADBAND, "внутри полосы: {duv_apart} по Duv");
}

// ---- Прогон сцены с двумя камерами ------------------------------------------------------------------------------

/// Кадр вклейки PiP (то, что получил бы кодер) для компоновки `rec`: вклейка второй камеры и фон основной.
fn render_pip_frame(context: &GpuContext, compositor: &mut PipCompositor, rec: &RecordedEncoderPip) -> Rgba8Image {
    let mut target = OffscreenTarget::new(context, ENCODER_EXTENT.width, ENCODER_EXTENT.height).expect("offscreen");
    target
        .render(|command_buffer, pass_target| {
            compositor.record(
                command_buffer,
                pass_target,
                &PipCompositeRequest {
                    transform: SurfaceTransform::Identity,
                    destination: LogicalRect::covering(vk::Extent2D {
                        width: ENCODER_EXTENT.width,
                        height: ENCODER_EXTENT.height,
                    }),
                    background: BackgroundColor::BLACK,
                    frame_slot: 0,
                    base: rec.base,
                    pip: rec.pip,
                    pip_card: rec.pip_card,
                    view: CompositeViewOptions::PASSTHROUGH,
                },
            )
        })
        .expect("offscreen render");
    let picture = target.readback().expect("readback");
    compositor.release_slot_after_fence(0).expect("release slot");
    picture
}

/// Итог прогона: картинка вклейки по периодам, события рендера и журнал.
struct SceneRun {
    pictures: Vec<Rgba8Image>,
    main_event: Option<SceneMemoryResetEvent>,
    secondary_event: Option<SceneSecondaryResetEvent>,
    journal: JournalFile,
    /// Метки задней камеры по периодам (метка кадра границы — по номеру периода).
    rear_timestamps: Vec<i64>,
}

/// Как подаётся период: сдвиг метки фронталки от метки задней и подсказки HAL.
struct TickPlan {
    front_minus_rear_ns: i64,
}

/// Параметры прогона.
struct RunSpec {
    /// Сколько периодов подаётся всего.
    total_ticks: usize,
    /// Перед каким периодом отправляется граница (номер кадра границы равен номеру периода). `None` — без границы.
    boundary_before_tick: Option<usize>,
    /// С какого кадра фронталки её подсказки дают белую сцены.
    white_in_scene_from_front_frame: usize,
    /// Период, в котором метка фронталки сдвинута (иначе обычный сдвиг: фронталка снята раньше задней).
    shifted_front_tick: Option<(usize, i64)>,
    /// Период, с которого подаётся только задняя (поток фронталки кончился).
    front_ends_before_tick: Option<usize>,
    /// Взвод без второй камеры.
    dual_cam_off: bool,
}

impl RunSpec {
    fn plan_for(&self, tick: usize) -> TickPlan {
        let front_minus_rear_ns = match self.shifted_front_tick {
            Some((shifted, offset)) if shifted == tick => offset,
            _ => -FRONT_PHASE_LEAD_NS,
        };
        TickPlan { front_minus_rear_ns }
    }
}

fn collect_events(
    rig: &mut DualRig,
    main_event: &mut Option<SceneMemoryResetEvent>,
    secondary_event: &mut Option<SceneSecondaryResetEvent>,
) {
    for record in rig.backend.drain_finished_video_probe_commands() {
        match record.outcome {
            VideoProbeCommandOutcome::SceneMemoryReset(event) => *main_event = Some(event),
            VideoProbeCommandOutcome::SceneSecondaryMemoryReset(event) => *secondary_event = Some(event),
            _ => {}
        }
    }
}

fn run_scene(label: &str, spec: &RunSpec) -> Option<SceneRun> {
    let probe = JournalProbe::recording(label);
    let mut rig = DualRig::with_journal(probe.sink())?;
    let log = Arc::new(Mutex::new(DualCamSinkLog::default()));
    let sink = Box::new(DualCamHeadlessSink::new(
        rig.backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    let dual_cam = if spec.dual_cam_off {
        DualCamArm::Off
    } else {
        rear_plus_front()
    };
    arm_and_attach_sink(&mut rig.backend, spec_30(dual_cam), sink, START_AT_ANY_FRAME);
    let mut compositor = PipCompositor::new(rig.backend.context(), OffscreenTarget::FORMAT, 1).expect("pip compositor");

    let (mut main_event, mut secondary_event) = (None, None);
    let mut pictures = Vec::new();
    let mut rear_timestamps = Vec::new();
    let mut front_frame = 0_usize;
    let mut frames_seen = 0_usize;
    for tick in 0..spec.total_ticks {
        if spec.boundary_before_tick == Some(tick) {
            let armed = rig.backend.apply_video_probe_command(VideoProbeCommand::SceneBoundary {
                request: REQUEST,
                from_sequence: u64::try_from(tick).expect("номер периода"),
            });
            assert!(
                matches!(armed, VideoProbeCommandOutcome::SceneBoundaryArmed { .. }),
                "{armed:?}"
            );
        }
        if spec.front_ends_before_tick == Some(tick) {
            rig.secondary.producer().end_stream(rig.secondary_epoch);
        }
        let front_present = spec.front_ends_before_tick.is_none_or(|ends| tick < ends);
        let rear_ts = if front_present {
            let hints = front_hints_at(front_frame, spec.white_in_scene_from_front_frame);
            front_frame += 1;
            rig.tick_both_cameras_shaped(spec.plan_for(tick).front_minus_rear_ns, hints)
        } else {
            rig.tick_rear_only()
        };
        rear_timestamps.push(rear_ts);
        collect_events(&mut rig, &mut main_event, &mut secondary_event);
        // Картинка вклейки периода: компоновка, показанная кодеру в этот период (по одной на период при парах).
        let frames = log.lock().expect("log").frames.clone();
        if frames.len() > frames_seen {
            frames_seen = frames.len();
            let last = frames.last().expect("компоновка периода");
            pictures.push(render_pip_frame(rig.backend.context(), &mut compositor, last));
        }
    }
    // Хвост: события, пришедшие после последнего периода.
    collect_events(&mut rig, &mut main_event, &mut secondary_event);
    if spec.boundary_before_tick.is_some() {
        let finished = rig
            .backend
            .apply_video_probe_command(VideoProbeCommand::SceneFinished { request: REQUEST });
        assert_eq!(finished, VideoProbeCommandOutcome::Applied);
    }
    drop(compositor);
    if spec.front_ends_before_tick.is_some() {
        // Поток фронталки уже закончен тестом: `finish` стенда завершает его повторно, а это не то, что проверяется.
        assert!(rig.backend.detach().is_some());
        rig.primary.producer().end_stream(rig.primary_epoch);
    } else {
        rig.finish();
    }
    Some(SceneRun {
        pictures,
        main_event,
        secondary_event,
        journal: probe.finish(),
        rear_timestamps,
    })
}

fn boundary_run_spec() -> RunSpec {
    RunSpec {
        total_ticks: PRE_SCENE_TICKS + 1 + SCENE_TICKS,
        boundary_before_tick: Some(PRE_SCENE_TICKS),
        white_in_scene_from_front_frame: SCENE_WHITE_FROM_FRONT_FRAME,
        shifted_front_tick: None,
        front_ends_before_tick: None,
        dual_cam_off: false,
    }
}

#[test]
fn after_the_boundary_the_second_camera_picture_is_exactly_the_picture_of_a_fresh_start_on_the_same_frames() {
    let Some(with_boundary) = run_scene("secondary-with-boundary", &boundary_run_spec()) else {
        return;
    };
    // Контроль: те же кадры без границы — удержание белого осталось на `W0` и картинка другая.
    let Some(without_boundary) = run_scene(
        "secondary-control",
        &RunSpec {
            boundary_before_tick: None,
            ..boundary_run_spec()
        },
    ) else {
        return;
    };
    // Свежий старт: те же кадры сцены, начиная с первого кадра фронталки не раньше границы.
    let Some(fresh) = run_scene(
        "secondary-fresh",
        &RunSpec {
            total_ticks: SCENE_TICKS,
            boundary_before_tick: None,
            white_in_scene_from_front_frame: 0,
            ..boundary_run_spec()
        },
    ) else {
        return;
    };
    let scene_start = SCENE_WHITE_FROM_FRONT_FRAME;
    assert_eq!(with_boundary.pictures.len(), PRE_SCENE_TICKS + 1 + SCENE_TICKS);
    assert_eq!(fresh.pictures.len(), SCENE_TICKS);

    for index in 0..SCENE_TICKS {
        let after_boundary = &with_boundary.pictures[scene_start + index];
        let fresh_picture = &fresh.pictures[index];
        // `assert!` вместо `assert_eq!`: при расхождении не печатать мегабайты пикселей.
        assert!(
            after_boundary.pixels == fresh_picture.pixels,
            "кадр сцены {index}: картинка второй камеры после границы равна свежему старту"
        );
        assert!(
            without_boundary.pictures[scene_start + index].pixels != fresh_picture.pixels,
            "кадр сцены {index}: без границы удержание белого меняет картинку (иначе сравнение ничего не доказывало)"
        );
    }
    // До сцены граница ничего не меняет: кадры до первого кадра сцены фронталки те же, что без границы.
    for index in 0..scene_start {
        assert!(
            with_boundary.pictures[index].pixels == without_boundary.pictures[index].pixels,
            "кадр {index} до сцены не должен зависеть от границы"
        );
    }
    assert!(
        without_boundary.secondary_event.is_none(),
        "без границы события сброса нет"
    );
}

#[test]
fn the_secondary_event_names_its_own_frame_and_owner_and_the_journal_names_the_stream() {
    let Some(run) = run_scene("secondary-event", &boundary_run_spec()) else {
        return;
    };
    let main = run.main_event.expect("событие основной камеры");
    let secondary = run.secondary_event.expect("событие второй камеры");

    // Основная: граница — кадр с номером периода, а вторая камера в её событии не названа.
    assert_eq!(main.from_sequence, PRE_SCENE_TICKS as u64);
    assert!(
        main.owners
            .iter()
            .all(|reset| reset.owner != SceneMemoryOwner::SecondaryWhiteStabilizer),
        "владельцы основной: {:?}",
        main.owners
    );
    // Вторая: граница — метка кадра границы основной; сброс — перед первым кадром фронталки не раньше неё.
    let boundary_timestamp = run.rear_timestamps[PRE_SCENE_TICKS];
    assert_eq!(secondary.request, REQUEST);
    assert_eq!(secondary.boundary_sensor_timestamp_ns, boundary_timestamp);
    assert_eq!(main.frame.sensor_timestamp_ns, boundary_timestamp);
    let expected_front_timestamp = run.rear_timestamps[SCENE_WHITE_FROM_FRONT_FRAME] - FRONT_PHASE_LEAD_NS;
    assert_eq!(secondary.frame.sensor_timestamp_ns, expected_front_timestamp);
    assert!(
        secondary.frame.sensor_timestamp_ns >= boundary_timestamp,
        "кадр сброса не раньше границы"
    );
    assert!(
        expected_front_timestamp - PERIOD_30_NS < boundary_timestamp,
        "кадр до него снят раньше границы: сброс именно на первом кадре сцены"
    );
    assert_eq!(
        secondary.frame.sequence, SCENE_WHITE_FROM_FRONT_FRAME as u64,
        "номер кадра — свой номер потока фронталки"
    );
    assert_eq!(secondary.timing, SecondaryResetTiming::BeforeFirstSceneFrame);
    assert_eq!(secondary.owners.len(), 1);
    assert_eq!(secondary.owners[0].owner, SceneMemoryOwner::SecondaryWhiteStabilizer);
    assert_eq!(secondary.owners[0].frame, secondary.frame);

    // Журнал: сброс второй камеры записан со своим потоком, кадром и меткой; основная — со своим.
    let resets = run.journal.events("memory_reset");
    let secondary_rows: Vec<_> = resets.iter().filter(|record| record["stream"] == "secondary").collect();
    assert_eq!(secondary_rows.len(), 1, "{resets:?}");
    assert_eq!(secondary_rows[0]["owner"], "secondary_white_stabilizer");
    assert_eq!(secondary_rows[0]["cause"], "scene_start");
    assert_eq!(secondary_rows[0]["seq"].as_u64(), Some(secondary.frame.sequence));
    assert_eq!(
        secondary_rows[0]["sensor_ns"].as_i64(),
        Some(secondary.frame.sensor_timestamp_ns)
    );
    let main_rows = resets.iter().filter(|record| record["stream"] == "main").count();
    assert_eq!(main_rows, main.owners.len(), "основная — по записи на владельца");
    assert_eq!(resets.len(), main_rows + 1, "других потоков в журнале нет");
}

#[test]
fn without_a_second_camera_the_main_event_comes_as_before_and_no_secondary_reset_exists() {
    let Some(run) = run_scene(
        "secondary-absent",
        &RunSpec {
            dual_cam_off: true,
            ..boundary_run_spec()
        },
    ) else {
        return;
    };
    let main = run.main_event.expect("событие основной камеры не зависит от второй");
    assert_eq!(main.from_sequence, PRE_SCENE_TICKS as u64);
    assert!(!main.owners.is_empty());
    assert_eq!(run.secondary_event, None, "второй камеры нет — события второй нет");
    assert!(
        run.journal
            .events("memory_reset")
            .iter()
            .all(|record| record["stream"] == "main"),
        "в журнале только основная"
    );
}

#[test]
fn a_second_camera_that_ended_before_the_boundary_leaves_the_main_event_alone() {
    let Some(run) = run_scene(
        "secondary-ended",
        &RunSpec {
            front_ends_before_tick: Some(PRE_SCENE_TICKS - 2),
            ..boundary_run_spec()
        },
    ) else {
        return;
    };
    let main = run.main_event.expect("событие основной камеры");
    assert_eq!(main.from_sequence, PRE_SCENE_TICKS as u64);
    assert_eq!(run.secondary_event, None, "поток второй кончился: сбрасывать нечего");
    assert!(
        run.journal
            .events("memory_reset")
            .iter()
            .all(|record| record["stream"] == "main"),
        "в журнале только основная"
    );
}

#[test]
fn second_camera_frames_processed_before_the_boundary_became_known_are_named_in_the_event() {
    // В периоде границы фронталка снята ПОЗЖЕ задней (метка не раньше границы) и успевает обработаться раньше, чем
    // основная примет кадр границы: шаги фронталки идут до шагов задней.
    let Some(run) = run_scene(
        "secondary-early",
        &RunSpec {
            shifted_front_tick: Some((PRE_SCENE_TICKS, 5_000_000)),
            ..boundary_run_spec()
        },
    ) else {
        return;
    };
    let secondary = run.secondary_event.expect("событие второй камеры");
    assert_eq!(
        secondary.timing,
        SecondaryResetTiming::AfterSceneFramesWereProcessed,
        "{secondary:?}"
    );
    assert_eq!(
        secondary.frame.sequence, SCENE_WHITE_FROM_FRONT_FRAME as u64,
        "сброс перед первым кадром фронталки, пришедшим после границы"
    );
}
