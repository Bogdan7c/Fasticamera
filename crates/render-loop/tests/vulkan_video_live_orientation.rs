//! Живая ориентация видеопути поверх настоящего `VulkanDisplayBackend` (RADV): поворот телефона БЕЗ пересборки цепочки,
//! заморозка «верха» на время записи с ориентацией файла, отложенный поворот и его возврат после стопа, повторный `Arm`
//! только с другой ориентацией и память, переживающая пересоздание рисовальщика.
//!
//! Все проверки — по ДИАГНОСТИКЕ (`stabilizer_orientation`, `orientation_frozen`, `live_orientation_*`,
//! `video_path_builds`) и исходам команд: это то, что видит приложение.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use camera_contract::geometry::SensorOrientation;
use lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    EncoderAttachRequest, RecordBoundary, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoPathPhase,
    VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeSinkDiagnostics,
    VideoStabilizationAttachConfig,
};
use render_loop::vulkan_backend::VulkanDisplayBackend;
use support::{Journal, fake_surface};
use video_contract::{HorizonBehavior, StabilizationMode, VideoFps};
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_spec, attach_encoder_command, disarm_and_settle};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode, VideoOrientationHint};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

/// Глубина окна look-ahead стенда (кадров): хвост стопа дописывают следующие кадры камеры.
const LOOK_AHEAD: usize = 3;
/// Шаг кадров стенда (60 к/с).
const FRAME_STEP_NS: i64 = 16_666_667;

/// Спецификация взвода со стабилизацией и ориентацией «верха» `orientation`.
fn stabilized_spec(orientation: VideoOrientationHint) -> VideoArmSpec {
    VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells { width: 4, height: 2 },
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode: StabilizationMode::Standard,
            look_ahead_frames: LOOK_AHEAD,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            orientation_hint: orientation,
            ..Default::default()
        }),
        ..arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

/// Стенд: настоящий бэкенд с присоединённой surface, поток камеры и источник гироскопа с нулевыми отсчётами.
struct Bench {
    backend: VulkanDisplayBackend,
    stream: RawFrameStream,
    epoch: StreamEpoch,
    returned: Arc<Returned>,
    journal: Arc<Journal>,
    motion: Arc<denoise_rig::FakeMotionSource>,
    frame_index: u64,
    sequence: i64,
    now_ns: i64,
}

impl Bench {
    fn start() -> Option<Self> {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_look_ahead_frames: LOOK_AHEAD as u32,
            ..RawFrameStreamConfig::default()
        });
        let motion = denoise_rig::FakeMotionSource::new(true);
        let mut backend = headless_camera_backend_with_white_or_skip(
            &render_config(),
            stream.viewfinder(),
            Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
            held_white(MANUAL_KELVIN),
        )?;
        backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
            .expect("surface");
        let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
        let epoch = stream.producer().begin_stream(passport).epoch;
        Some(Self {
            backend,
            stream,
            epoch,
            returned: Arc::new(Returned::default()),
            journal,
            motion,
            frame_index: 0,
            sequence: 1,
            now_ns: GRAY_TS,
        })
    }

    /// Подаёт `count` кадров камеры и рисует по тику на кадр.
    fn drive(&mut self, count: usize) {
        for _ in 0..count {
            self.now_ns += FRAME_STEP_NS;
            self.motion.push_zero_gyro_up_to(self.now_ns);
            offer_with_noise(&self.stream, self.epoch, self.now_ns, self.sequence, &self.returned);
            self.sequence += 1;
            assert_presented_or_skipped(
                self.backend
                    .render_and_present(timing_at(self.frame_index, self.now_ns)),
            );
            self.frame_index += 1;
        }
    }

    fn probe(&mut self) -> VideoProbeSinkDiagnostics {
        self.backend
            .diagnostics()
            .viewfinder
            .expect("диагностика видоискателя")
            .video_probe
    }

    fn command(&mut self, command: VideoProbeCommand) -> VideoProbeCommandOutcome {
        self.backend.apply_video_probe_command(command)
    }

    /// Подключение кодера со своей ориентацией файла (стенд `attach_encoder_command` берёт её из спецификации).
    fn attach_with_file_orientation(
        &mut self,
        spec: &VideoArmSpec,
        file_orientation: VideoOrientationHint,
    ) -> VideoProbeCommandOutcome {
        let surface = fake_surface(&self.journal, 11);
        self.command(VideoProbeCommand::AttachEncoder(EncoderAttachRequest {
            surface,
            expected: spec.encoder_format(),
            starts_at: START_AT_ANY_FRAME,
            file_orientation,
        }))
    }

    /// Штатный стоп: граница на последнем снятом кадре, хвост look-ahead дописывают следующие кадры камеры.
    fn stop_normally(&mut self) {
        let ends_at = RecordBoundary::from_nanos(self.now_ns);
        assert_eq!(
            self.command(VideoProbeCommand::DetachEncoder { ends_at }),
            VideoProbeCommandOutcome::Applied
        );
        // Хвост дописывают следующие кадры камеры; закрытие кодера доводят пробуждения потока (не больше 20 кадров).
        for _ in 0..20 {
            if self.probe().phase == VideoPathPhase::Armed {
                break;
            }
            self.drive(1);
        }
        assert_eq!(
            self.probe().phase,
            VideoPathPhase::Armed,
            "стоп завершён: кодер отключён, превью живёт"
        );
    }

    fn finish(mut self) {
        disarm_and_settle(&mut self.backend);
        self.stream.producer().end_stream(self.epoch);
        assert!(self.backend.detach().is_some());
        assert_no_validation_errors(self.backend.context());
    }
}

/// (1) Без пути и без стабилизатора ориентации менять негде — честный отказ; на взведённом пути с стабилизатором —
/// `Applied`, «верх» сменился, цепочка НЕ пересобиралась.
#[test]
fn live_orientation_is_rejected_without_a_path_or_stabilizer_and_applied_without_a_rebuild_otherwise() {
    let Some(mut bench) = Bench::start() else { return };
    let rejected = |outcome: VideoProbeCommandOutcome| matches!(outcome, VideoProbeCommandOutcome::Rejected { .. });

    assert!(
        rejected(bench.command(VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Portrait90))),
        "путь не взведён: отказ, а не молчаливое «ничего»"
    );

    // Путь взведён, но без стабилизатора: ориентация цепочку не определяет.
    let plain = arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    );
    arm(&mut bench.backend, plain);
    assert!(rejected(bench.command(VideoProbeCommand::SetLiveOrientation(
        VideoOrientationHint::Portrait90
    ))));
    assert_eq!(bench.probe().stabilizer_orientation, None);

    // Со стабилизатором.
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    let before = bench.probe();
    assert_eq!(before.stabilizer_orientation, Some(VideoOrientationHint::Landscape0));
    assert!(!before.orientation_frozen);
    assert_eq!(
        bench.command(VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Portrait90)),
        VideoProbeCommandOutcome::Applied
    );
    let after = bench.probe();
    assert_eq!(after.stabilizer_orientation, Some(VideoOrientationHint::Portrait90));
    assert_eq!(
        after.live_orientation_transitions,
        before.live_orientation_transitions + 1
    );
    assert_eq!(
        after.video_path_builds, before.video_path_builds,
        "поворот не пересобирает цепочку"
    );
    assert!(after.stabilization_active, "стабилизатор тот же, не пересозданный");
    // Та же ориентация повторно: исход прежний (`Applied`), переезд не начинается.
    assert_eq!(
        bench.command(VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Portrait90)),
        VideoProbeCommandOutcome::Applied
    );
    assert_eq!(
        bench.probe().live_orientation_transitions,
        after.live_orientation_transitions
    );
    // Кадры идут и после поворота.
    bench.drive(3);
    assert_eq!(bench.probe().video_path_builds, before.video_path_builds);

    bench.finish();
}

/// (2) Подключение кодера замораживает «верх» ориентацией файла атомарно с подключением.
#[test]
fn attaching_the_encoder_freezes_the_up_direction_with_the_file_orientation() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert!(!bench.probe().orientation_frozen);

    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Portrait90),
        VideoProbeCommandOutcome::Applied
    );
    let recording = bench.probe();
    assert!(recording.orientation_frozen, "запись: ориентация заморожена");
    assert_eq!(
        recording.stabilizer_orientation,
        Some(VideoOrientationHint::Portrait90),
        "«верх» = ориентация файла, а не живая ориентация до записи"
    );

    bench.drive(LOOK_AHEAD + 2);
    bench.stop_normally();
    bench.finish();
}

/// (3) Поворот во время записи откладывается (исход различим), ориентация не меняется; после штатного стопа заморозка
/// снята и применён ПОСЛЕДНИЙ отложенный поворот.
#[test]
fn rotation_during_recording_is_deferred_and_the_last_one_is_applied_after_a_normal_stop() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Landscape0),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(LOOK_AHEAD + 2);
    let recording = bench.probe();

    for hint in [
        VideoOrientationHint::ReversePortrait270,
        VideoOrientationHint::ReverseLandscape180,
    ] {
        assert_eq!(
            bench.command(VideoProbeCommand::SetLiveOrientation(hint)),
            VideoProbeCommandOutcome::DeferredWhileRecording
        );
    }
    let deferred = bench.probe();
    assert_eq!(
        deferred.stabilizer_orientation,
        Some(VideoOrientationHint::Landscape0),
        "файл пишется с одним «верхом»"
    );
    assert!(deferred.orientation_frozen);
    assert_eq!(deferred.live_orientation_deferred_while_recording, 2);
    assert_eq!(
        deferred.live_orientation_transitions,
        recording.live_orientation_transitions
    );
    assert_eq!(deferred.video_path_builds, recording.video_path_builds);

    bench.stop_normally();
    let stopped = bench.probe();
    assert!(!stopped.orientation_frozen, "после стопа заморозка снята");
    assert_eq!(
        stopped.stabilizer_orientation,
        Some(VideoOrientationHint::ReverseLandscape180),
        "последний отложенный поворот применён"
    );
    assert_eq!(
        stopped.live_orientation_transitions,
        deferred.live_orientation_transitions + 1,
        "отложенный поворот стал одним плавным переездом"
    );
    assert_eq!(
        bench.command(VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Portrait90)),
        VideoProbeCommandOutcome::Applied,
        "вне записи поворот снова применяется сразу"
    );
    bench.finish();
}

/// Запись без повторных запросов: после стопа ориентация остаётся ориентацией файла, заморозка снята.
#[test]
fn stop_without_deferred_rotation_releases_the_freeze_and_keeps_the_file_orientation() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Portrait90),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(LOOK_AHEAD + 2);
    let recording = bench.probe();
    bench.stop_normally();
    let stopped = bench.probe();
    assert!(!stopped.orientation_frozen);
    assert_eq!(stopped.stabilizer_orientation, Some(VideoOrientationHint::Portrait90));
    assert_eq!(
        stopped.live_orientation_transitions,
        recording.live_orientation_transitions
    );
    assert_eq!(stopped.live_orientation_deferred_while_recording, 0);
    bench.finish();
}

/// (4) Повторный `Arm`, отличающийся только ориентацией, не пересобирает цепочку; отличающийся чем-то ещё — пересобирает.
#[test]
fn re_arm_that_differs_only_in_orientation_does_not_rebuild_the_chain() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    let builds = bench.probe().video_path_builds;

    let turned = spec.with_orientation_hint(VideoOrientationHint::Portrait90);
    assert!(spec.differs_only_in_orientation_hint_from(&turned));
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(turned)),
        VideoProbeCommandOutcome::Applied
    );
    let after_turn = bench.probe();
    assert_eq!(
        after_turn.video_path_builds, builds,
        "Arm только с ориентацией не пересобирает"
    );
    assert_eq!(
        after_turn.stabilizer_orientation,
        Some(VideoOrientationHint::Portrait90)
    );
    assert_eq!(after_turn.live_orientation_transitions, 1);
    // Тот же Arm ещё раз — равная спецификация, ничего не происходит.
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(turned)),
        VideoProbeCommandOutcome::Applied
    );
    assert_eq!(bench.probe().video_path_builds, builds);

    // Контроль: другая частота кадров — уже другая цепочка, пересборка обязана произойти.
    let other_fps = VideoArmSpec {
        fps: VideoFps::Fps30,
        ..turned
    };
    assert!(!turned.differs_only_in_orientation_hint_from(&other_fps));
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(other_fps)),
        VideoProbeCommandOutcome::Applied
    );
    assert_eq!(bench.probe().video_path_builds, builds + 1);
    bench.finish();
}

/// `Arm` только с ориентацией во время записи: цепочка заперта, ориентация откладывается (а не отказ и не пересборка).
#[test]
fn re_arm_with_a_new_orientation_during_recording_is_deferred_not_rebuilt() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Landscape0),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(LOOK_AHEAD + 2);
    let builds = bench.probe().video_path_builds;
    let turned = spec.with_orientation_hint(VideoOrientationHint::Portrait90);
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(turned)),
        VideoProbeCommandOutcome::DeferredWhileRecording
    );
    let deferred = bench.probe();
    assert_eq!(deferred.video_path_builds, builds);
    assert_eq!(deferred.stabilizer_orientation, Some(VideoOrientationHint::Landscape0));
    // Другая цепочка в записи — по-прежнему отказ.
    let other_fps = VideoArmSpec {
        fps: VideoFps::Fps30,
        ..spec
    };
    assert!(matches!(
        bench.command(VideoProbeCommand::Arm(other_fps)),
        VideoProbeCommandOutcome::Rejected { .. }
    ));
    bench.stop_normally();
    assert_eq!(
        bench.probe().stabilizer_orientation,
        Some(VideoOrientationHint::Portrait90),
        "ориентация из повторного Arm применена после стопа"
    );
    bench.finish();
}

/// (5) Память переживает пересоздание рисовальщика: поворот до пересоздания не теряется (взвод поднимается с актуальной
/// ориентацией, а не с той, что была в `Arm`).
#[test]
fn live_orientation_survives_the_painter_being_recreated() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert_eq!(
        bench.command(VideoProbeCommand::SetLiveOrientation(
            VideoOrientationHint::ReversePortrait270
        )),
        VideoProbeCommandOutcome::Applied
    );

    assert!(bench.backend.detach().is_some());
    bench
        .backend
        .attach(fake_surface(&bench.journal, 12), DISPLAY_SIZE)
        .expect("surface again");
    bench.drive(2);
    let restored = bench.probe();
    assert_eq!(restored.phase, VideoPathPhase::Armed, "взвод восстановлен");
    assert_eq!(
        restored.stabilizer_orientation,
        Some(VideoOrientationHint::ReversePortrait270),
        "ориентация, принятая после Arm, восстановлена"
    );
    bench.finish();
}

/// (5b) То же при потере кодера: поворот, отложенный на время записи, не пропадает, когда запись оборвана пересозданием
/// рисовальщика, — новый путь поднимается с ним и без заморозки.
#[test]
fn rotation_deferred_during_recording_survives_the_encoder_lost_to_a_recreated_painter() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Landscape0),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(LOOK_AHEAD + 2);
    assert_eq!(
        bench.command(VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Portrait90)),
        VideoProbeCommandOutcome::DeferredWhileRecording
    );

    assert!(bench.backend.detach().is_some());
    bench
        .backend
        .attach(fake_surface(&bench.journal, 13), DISPLAY_SIZE)
        .expect("surface again");
    bench.drive(2);
    let restored = bench.probe();
    assert!(!restored.orientation_frozen, "новая запись не идёт: заморозки нет");
    assert_eq!(
        restored.stabilizer_orientation,
        Some(VideoOrientationHint::Portrait90),
        "отложенный поворот пережил потерю кодера"
    );
    bench.finish();
}

/// Снятие взвода во время записи доводит путь до `Disarmed`: кодер закрыт, диагностика ориентации не висит на мёртвом
/// стабилизаторе.
#[test]
fn disarm_during_recording_closes_the_encoder_and_leaves_no_stale_orientation() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    arm(&mut bench.backend, spec);
    bench.drive(2);
    assert_eq!(
        bench.attach_with_file_orientation(&spec, VideoOrientationHint::Portrait90),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(LOOK_AHEAD + 2);
    assert_eq!(
        bench.command(VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Landscape0)),
        VideoProbeCommandOutcome::DeferredWhileRecording
    );
    disarm_and_settle(&mut bench.backend);
    let disarmed = bench.probe();
    assert_eq!(disarmed.phase, VideoPathPhase::Disarmed);
    assert_eq!(disarmed.stabilizer_orientation, None);
    assert!(!disarmed.orientation_frozen);
    assert_eq!(disarmed.encoder_sessions_closed, 1);
    bench.stream.producer().end_stream(bench.epoch);
    assert!(bench.backend.detach().is_some());
    assert_no_validation_errors(bench.backend.context());
}

/// Подключение кодера к НЕвзведённому пути не замораживает ничего и не создаёт состояния.
#[test]
fn attach_without_an_armed_path_is_rejected_and_freezes_nothing() {
    let Some(mut bench) = Bench::start() else { return };
    let spec = stabilized_spec(VideoOrientationHint::Landscape0);
    let outcome = attach_encoder_command(&mut bench.backend, &bench.journal, 14, &spec, START_AT_ANY_FRAME);
    assert!(
        matches!(outcome, VideoProbeCommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );
    let probe = bench.probe();
    assert!(!probe.orientation_frozen);
    assert_eq!(probe.stabilizer_orientation, None);
    bench.stream.producer().end_stream(bench.epoch);
    assert!(bench.backend.detach().is_some());
}
