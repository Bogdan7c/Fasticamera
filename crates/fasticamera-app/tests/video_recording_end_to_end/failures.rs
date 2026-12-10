//! Отказы записи, пойманные на стыке «рекордер ↔ платформа ↔ рендер»: нет места, кодер не открылся, кодер упал
//! посреди записи. Каждый тест проверяет и ТИП отказа, и то, что система после него цела (ничего не утекло и
//! следующая запись стартует).

use std::sync::Arc;
use std::time::Duration;

use fasticamera::gpu_services::RenderStatusSource;
use fasticamera::video_recording::{ProductVideoRecorder, VideoStartFailure, VideoStopOutcome};
use fasticamera::viewfinder_control::RenderControl;
use render_loop::viewfinder::{
    EncoderLoss, EncoderLossCause, VideoProbeChainMode, VideoProbeCommandKind, VideoProbeSinkDiagnostics,
};
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::VideoRecorderFailure;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, Mp4MuxerBackend, RecordingState, StorageDestination,
    VideoDeviceLimits, VideoProfileRequest, VideoStopReason, resolve_video_profile,
};
use video_output::CoordinatorAction;

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, RecordingPlatformBridge};
use super::render_status_fakes::render_status_with_probe;

/// Свободное место, при котором запись заведомо возможна (20 ГиБ).
const PLENTY_OF_SPACE_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// Свободное место ниже резерва старта (900 МиБ при пороге в 5 ГиБ).
const BELOW_RESERVE_BYTES: u64 = 900 * 1024 * 1024;
/// Поворот телефона для записи (портрет).
const PORTRAIT_ORIENTATION_DEGREES: u16 = 90;
/// Предел ожидания финализации файла.
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(5);

/// Рекордер на фейковой платформе и рендере.
struct Rig {
    platform: Arc<FakeShellPlatform>,
    render: Arc<FakeRender>,
    clock: Arc<FakeClock>,
    recorder: ProductVideoRecorder,
}

fn rig(free_bytes: u64) -> Rig {
    let platform = Arc::new(FakeShellPlatform::new(free_bytes));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let recorder = ProductVideoRecorder::new(
        Arc::new(RecordingPlatformBridge(Arc::clone(&platform))),
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn video_output::ClockPort>,
    );
    Rig {
        platform,
        render,
        clock,
        recorder,
    }
}

/// Рекордер, который, как в продукте, читает статус рендера (подтверждения команд, счётчики потерь кодера).
fn rig_observing_render(free_bytes: u64) -> Rig {
    let Rig {
        platform,
        render,
        clock,
        recorder,
    } = rig(free_bytes);
    let recorder = recorder.with_render_status(Arc::clone(&render) as Arc<dyn RenderStatusSource>);
    Rig {
        platform,
        render,
        clock,
        recorder,
    }
}

/// Старт записи с типизированной причиной отказа.
fn try_start(rig: &mut Rig) -> Result<(), VideoStartFailure> {
    let profile = resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447());
    rig.recorder.try_start_with_mp4_muxer(
        &profile,
        StorageDestination::DefaultMediaStore,
        LowSpaceWarningThreshold::Gb5,
        PORTRAIT_ORIENTATION_DEGREES,
        AudioRecordingConfig::default(),
        VideoProbeChainMode::UnifiedVideoIsp,
        Mp4MuxerBackend::SystemMediaMuxer,
        None,
    )
}

#[test]
fn low_storage_space_refuses_the_start_with_the_storage_full_failure_and_opens_nothing() {
    let mut rig = rig(BELOW_RESERVE_BYTES);
    assert_eq!(try_start(&mut rig), Err(VideoStartFailure::StorageFull));
    assert_eq!(
        rig.recorder.recording_state(),
        RecordingState::Failed(VideoStopReason::StorageFullHardStop),
        "рекордер помнит причину отказа, пока его не вернут в покой"
    );
    assert!(
        rig.platform.opened_specs().is_empty(),
        "кодер не должен был открываться"
    );
    assert!(
        !rig.platform.events().iter().any(|event| event == "sound:video_start"),
        "звук старта не играет при отказе: {:?}",
        rig.platform.events()
    );
}

#[test]
fn encoder_open_failure_is_reported_as_encoder_failed_leaves_nothing_behind_and_the_next_start_works() {
    let mut rig = rig(PLENTY_OF_SPACE_BYTES);
    rig.platform.fail_next_open(VideoRecorderFailure::EncoderStartFailed {
        reason: "кодер занят другим приложением".to_owned(),
    });

    let failure = try_start(&mut rig).expect_err("открытие кодера отказало");
    assert!(
        matches!(&failure, VideoStartFailure::EncoderFailed { detail } if detail.contains("кодер занят")),
        "причина отказа дошла до вызывающего: {failure:?}"
    );
    assert!(
        matches!(
            rig.recorder.recording_state(),
            RecordingState::Failed(VideoStopReason::EncoderOrMuxerError { ref detail }) if detail.contains("кодер занят")
        ),
        "{:?}",
        rig.recorder.recording_state()
    );
    let events = rig.platform.events();
    assert!(events.iter().any(|event| event == "encoder:open_failed"), "{events:?}");
    assert!(
        !events.iter().any(|event| event == "render:attach"),
        "рендеру кодер не отдавали: {events:?}"
    );
    let started = events.iter().filter(|event| event.starts_with("fg:start")).count();
    let stopped = events.iter().filter(|event| event.starts_with("fg:stop")).count();
    assert_eq!(started, 1, "служба записи запускалась до открытия кодера: {events:?}");
    assert_eq!(
        started, stopped,
        "фоновая служба записи не должна остаться висеть: {events:?}"
    );

    // Подготовленный отказ одноразовый: после возврата в покой следующая запись стартует и сохраняется.
    rig.recorder
        .reset_to_idle()
        .expect("возврат рекордера в покой после отказа");
    assert_eq!(rig.recorder.recording_state(), RecordingState::Idle);
    try_start(&mut rig).expect("повторный старт после отказа кодера");
    assert_eq!(rig.recorder.recording_state(), RecordingState::Recording);
    let outcome = rig
        .recorder
        .stop_and_finalize(VideoStopReason::UserStopped, rig.render.as_ref(), FINALIZE_TIMEOUT)
        .expect("стоп");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)), "{outcome:?}");
}

#[test]
fn encoder_failure_mid_stream_asks_for_a_finalize_and_the_file_is_still_saved_with_the_reason() {
    let mut rig = rig(PLENTY_OF_SPACE_BYTES);
    try_start(&mut rig).expect("старт");
    assert_eq!(rig.recorder.recording_state(), RecordingState::Recording);
    assert_eq!(
        rig.recorder.poll_tick(ThermalStatus::None, None),
        CoordinatorAction::Continue,
        "пока кодер здоров, запись идёт"
    );

    rig.platform
        .set_mid_stream_failure(Some(VideoRecorderFailure::EncoderFailedMidStream {
            reason: "аппаратный кодер завис".to_owned(),
        }));
    rig.clock.advance_ms(1_200);
    let action = rig.recorder.poll_tick(ThermalStatus::None, None);
    let CoordinatorAction::NeedFinalize(VideoStopReason::EncoderOrMuxerError { detail }) = action else {
        panic!("отказ кодера обязан потребовать финализацию с причиной сбоя кодера: {action:?}");
    };
    assert!(detail.contains("аппаратный кодер завис"), "{detail}");

    // Финализация по этой причине: запись заканчивается, платформа получает завершение кодера.
    rig.platform.set_mid_stream_failure(None);
    let outcome = rig
        .recorder
        .stop_and_finalize(
            VideoStopReason::EncoderOrMuxerError { detail },
            rig.render.as_ref(),
            FINALIZE_TIMEOUT,
        )
        .expect("финализация после сбоя");
    // Ровно один исход: файл сохранён и несёт причину сбоя кодера (так обещает имя теста); «Failed» тут — провал.
    let VideoStopOutcome::SavedWithReason { reason, .. } = &outcome else {
        panic!("после сбоя кодера файл должен быть сохранён с причиной: {outcome:?}");
    };
    assert!(
        matches!(reason, VideoStopReason::EncoderOrMuxerError { detail } if detail.contains("аппаратный кодер завис")),
        "причина сохранённого файла — сбой кодера: {reason:?}"
    );
    assert_eq!(rig.recorder.recording_state(), RecordingState::Idle);
    let events = rig.platform.events();
    let position = |needle: &str| {
        events
            .iter()
            .position(|event| event.starts_with(needle))
            .unwrap_or_else(|| panic!("в журнале платформы нет события `{needle}`: {events:?}"))
    };
    assert!(
        position("render:detach") < position("encoder:finish"),
        "сначала рендер отцепляет кодер, потом файл закрывается: {events:?}"
    );
}

#[test]
fn a_render_that_lost_the_encoder_mid_recording_ends_the_recording_with_the_reason_and_keeps_the_file() {
    let mut rig = rig_observing_render(PLENTY_OF_SPACE_BYTES);
    // Потеря кодера случилась ещё до этой записи: она не должна её останавливать.
    let earlier_loss = VideoProbeSinkDiagnostics {
        encoders_lost: 1,
        ..VideoProbeSinkDiagnostics::default()
    };
    rig.render.status.lock().unwrap().backend.viewfinder = render_status_with_probe(&rig.render, earlier_loss.clone())
        .backend
        .viewfinder;
    try_start(&mut rig).expect("старт");
    let healthy = render_status_with_probe(&rig.render, earlier_loss);
    assert_eq!(
        rig.recorder.poll_tick(ThermalStatus::None, Some(&healthy)),
        CoordinatorAction::Continue,
        "старые потери рендера новую запись не останавливают"
    );

    // Рендер потерял кодер ЭТОЙ записи (пересоздан рисовальщик камеры): файл оборван, запись не «идёт как ни в чём не бывало».
    let lost = render_status_with_probe(
        &rig.render,
        VideoProbeSinkDiagnostics {
            encoders_lost: 2,
            last_encoder_loss: Some(EncoderLoss {
                cause: EncoderLossCause::PainterRebuilt,
                last_written_sensor_ts_ns: Some(1_234),
            }),
            ..VideoProbeSinkDiagnostics::default()
        },
    );
    let action = rig.recorder.poll_tick(ThermalStatus::None, Some(&lost));
    let CoordinatorAction::NeedFinalize(reason @ VideoStopReason::EncoderOrMuxerError { .. }) = action else {
        panic!("потеря кодера рендером обязана потребовать финализацию с причиной сбоя кодера: {action:?}");
    };
    let VideoStopReason::EncoderOrMuxerError { detail } = &reason else {
        unreachable!("совпадение выше")
    };
    assert!(detail.contains("PainterRebuilt") && detail.contains("1234"), "{detail}");

    // Файл сохраняется с причиной, а следующая запись не наследует чужую потерю.
    let outcome = rig
        .recorder
        .stop_and_finalize(reason, rig.render.as_ref(), FINALIZE_TIMEOUT)
        .expect("финализация после потери кодера");
    assert!(
        matches!(outcome, VideoStopOutcome::SavedWithReason { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        rig.recorder.poll_tick(ThermalStatus::None, Some(&lost)),
        CoordinatorAction::Continue,
        "после стопа надзор выключен: записи нет — требовать нечего"
    );
}

#[test]
fn an_attach_the_render_never_confirms_is_cancelled_in_the_render_before_the_codec_is_rolled_back() {
    // Цель кодера строится на служебном потоке рендера дольше срока ожидания (горячий телефон). Откат закрывает кодер,
    // поэтому приложение обязано отменить подключение: иначе рендер достроит цель на закрытой Surface и застрянет в
    // `Recording`, а следующий старт получит `AlreadyAttached`.
    let mut rig = rig_observing_render(PLENTY_OF_SPACE_BYTES);
    rig.render
        .unanswered_attach
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let failure = try_start(&mut rig).expect_err("рендер не подтвердил подключение");

    assert!(
        matches!(&failure, VideoStartFailure::PreviewChainRejected { detail } if detail.contains("за срок")),
        "{failure:?}"
    );
    let commands = rig.render.video_commands.lock().unwrap().clone();
    let attach_at = commands
        .iter()
        .position(|kind| *kind == VideoProbeCommandKind::AttachEncoder)
        .expect("подключение отправлено");
    assert_eq!(
        commands.get(attach_at + 1),
        Some(&VideoProbeCommandKind::DetachEncoder),
        "сразу после срока отправлена отмена подключения: {commands:?}"
    );
    assert!(
        !rig.render.encoder_is_attached(),
        "рендер не держит кодер после отката записи"
    );
}

#[test]
fn render_command_log_counts_every_applied_command_exactly_once() {
    // Регрессия фейка рендера: раньше команда считалась применённой дважды и журнал врал.
    let mut rig = rig(PLENTY_OF_SPACE_BYTES);
    try_start(&mut rig).expect("старт");
    rig.recorder
        .stop_and_finalize(VideoStopReason::UserStopped, rig.render.as_ref(), FINALIZE_TIMEOUT)
        .expect("стоп");

    let delivered = rig.render.video_commands.lock().unwrap().len() as u64;
    let log = rig.render.status.lock().unwrap().video_probe_commands.clone();
    assert!(delivered >= 3, "взвод, подключение и отключение кодера: {delivered}");
    assert_eq!(
        log.applied, delivered,
        "каждая доставленная команда учтена как применённая ровно один раз (отказов {})",
        log.rejected
    );
}

#[test]
fn pause_not_delivered_to_the_render_is_rolled_back_so_the_recorder_and_the_render_never_disagree() {
    let mut rig = rig(PLENTY_OF_SPACE_BYTES);
    try_start(&mut rig).expect("старт");
    rig.render.make_undeliverable(Some(VideoProbeCommandKind::Pause));

    let error = rig.recorder.pause().expect_err("рендер не принял паузу");

    assert!(error.contains("Pause"), "{error}");
    assert_eq!(
        rig.recorder.recording_state(),
        RecordingState::Recording,
        "рендер не на паузе — и запись не на паузе: расхождения нет"
    );
    // Откат не оставил следов: следующая пауза проходит и обе стороны на паузе.
    rig.render.make_undeliverable(None);
    rig.recorder.pause().expect("пауза после восстановления доставки");
    assert_eq!(rig.recorder.recording_state(), RecordingState::Paused);
    assert!(rig.platform.events().iter().any(|event| event == "render:pause"));
}

#[test]
fn resume_not_delivered_to_the_render_keeps_the_recorder_paused_like_the_render() {
    let mut rig = rig(PLENTY_OF_SPACE_BYTES);
    try_start(&mut rig).expect("старт");
    rig.clock.advance_ms(500);
    rig.recorder.pause().expect("пауза");
    rig.render.make_undeliverable(Some(VideoProbeCommandKind::Resume));
    rig.clock.advance_ms(700);

    let error = rig.recorder.resume().expect_err("рендер не принял возобновление");

    assert!(error.contains("Resume"), "{error}");
    assert_eq!(
        rig.recorder.recording_state(),
        RecordingState::Paused,
        "рендер остался на паузе — запись тоже на паузе"
    );
    rig.render.make_undeliverable(None);
    rig.clock.advance_ms(300);
    rig.recorder
        .resume()
        .expect("возобновление после восстановления доставки");
    assert_eq!(rig.recorder.recording_state(), RecordingState::Recording);
}

#[test]
fn one_shot_stop_closes_the_file_before_the_camera_is_handed_back() {
    let mut rig = rig(PLENTY_OF_SPACE_BYTES);
    try_start(&mut rig).expect("старт разовой записи");

    rig.recorder
        .stop_and_finalize(VideoStopReason::UserStopped, rig.render.as_ref(), FINALIZE_TIMEOUT)
        .expect("стоп");

    let events = rig.platform.events();
    let position = |needle: &str| {
        events
            .iter()
            .position(|event| event == needle)
            .unwrap_or_else(|| panic!("нет события `{needle}`: {events:?}"))
    };
    assert!(
        position("encoder:finish") < position("render:disarm"),
        "возврат камеры (до нескольких секунд ожиданий) не должен держать файл незакрытым: {events:?}"
    );
    assert!(position("render:detach") < position("encoder:finish"), "{events:?}");
}
