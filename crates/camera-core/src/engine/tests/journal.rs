//! Журнал («чёрный ящик») получает факты движка у владельца: завершённая смена объектива и откат частоты.
//! Стенд — настоящий `JournalService` во временном каталоге, подставной бэкенд камеры; проверяется то, что
//! реально легло в файл, а не факт вызова приёмника.

use camera_contract::fixtures::camera_id;
use camera_contract::ids::{LensFacing, LensRole};
use frame_journal::{BeginOutcome, JournalDesired, JournalSink};

use super::lens_support::LensRig;
use super::*;
use crate::backend::{ConfigureFailure, OpenFailure, UnsupportedStream};
use crate::config::FrameRateFallback;
use crate::journal_test_support::{JournalProbe, records_with, started_path};

fn not_achievable_60() -> ConfigureFailure {
    ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable {
        requested: TargetFrameRate::new(60).expect("60 к/с"),
    })
}

/// Итог сценария «ширик → ультраширик»: события движка и состояние смены (для сравнения с выключенным журналом).
fn run_lens_switch(journal: JournalSink) -> (Vec<CameraEvent>, crate::lens_status::LensStatus) {
    let mut lens = LensRig::streaming_on_wide_with_journal(journal);
    lens.intent(LensFacing::Back, 0.6);
    lens.rig.now += Duration::from_millis(480);
    lens.frames(1);
    let events = lens.rig.fresh_events();
    (events, lens.rig.engine.status().lens)
}

/// Сценарий отката 60 → 30 к/с: события движка и итоговая сессия.
fn run_degradation(journal: JournalSink) -> (Vec<CameraEvent>, String) {
    let mut config = CameraEngineConfig::default();
    config.stream.frame_rate_fallback = FrameRateFallback::default();
    let mut rig = Rig::with_config_and_journal(config, journal);
    rig.send(CameraCommand::Open { target: wide() });
    rig.fake.push_configure_failure(not_achievable_60());
    rig.send(CameraCommand::Configure {
        mode: mode_raw10_4x3_at(60),
    });
    rig.send(CameraCommand::StartStreaming {
        intent: CaptureIntent::Preview,
    });
    let events = rig.fresh_events();
    (events, rig.state_name().to_owned())
}

#[test]
fn completed_lens_switch_lands_in_the_journal_with_the_new_camera() {
    let probe = JournalProbe::enabled();
    let path = started_path(probe.start_recording());

    let (events, status) = run_lens_switch(probe.sink());
    let lines = probe.finish(&path);

    let switched = records_with(&lines, "action", "action", "lens_switched");
    assert_eq!(switched.len(), 1, "одна смена объектива — одна запись: {lines:?}");
    assert_eq!(switched[0]["camera"], "ultra_wide");
    assert!(switched[0]["t"].as_u64().unwrap_or(0) > 0, "запись несёт время");
    // Движок при этом сделал то же, что всегда: событие для потребителей и новое состояние смены.
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, CameraEvent::LensSwitched { .. }))
            .count(),
        1
    );
    assert_eq!(
        status.switch,
        crate::lens_status::LensSwitchState::Steady {
            role: LensRole::UltraWide
        }
    );
}

/// Пересборка потока по просьбе приложения (тумблер «RAW Scene») оставляет в кадрах паузу: журнал называет её причину.
/// Отказанная просьба паузы не даёт и записи не оставляет.
#[test]
fn an_accepted_stream_restart_lands_in_the_journal_and_a_refused_one_does_not() {
    let probe = JournalProbe::enabled();
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());

    lens.rig.send(CameraCommand::SetVideoRecordingActivity {
        activity: camera_contract::flash::VideoRecordingActivity::Active,
    });
    let refused = lens.rig.send(CameraCommand::RestartStream);
    lens.rig.send(CameraCommand::SetVideoRecordingActivity {
        activity: camera_contract::flash::VideoRecordingActivity::Inactive,
    });
    let accepted = lens.rig.send(CameraCommand::RestartStream);
    let lines = probe.finish(&path);

    assert_eq!(
        refused,
        CommandOutcome::InvalidState(crate::command::InvalidStateReason::RestartForbiddenDuringRecording)
    );
    assert_eq!(accepted, CommandOutcome::Accepted);
    assert_eq!(
        records_with(&lines, "action", "action", "camera_stream_restart").len(),
        1,
        "одна принятая пересборка — одна запись: {lines:?}"
    );
}

#[test]
fn return_to_the_same_lens_after_a_failed_switch_is_not_a_lens_switch() {
    let probe = JournalProbe::enabled();
    let path = started_path(probe.start_recording());

    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    lens.rig.fake.push_open_result(Err(OpenFailure::Unavailable {
        reason: camera_contract::availability::CameraUnavailableReason::DeviceFailure,
    }));
    lens.intent(LensFacing::Back, 0.6);
    lens.frames(1);
    let events = lens.rig.fresh_events();
    assert!(
        events.contains(&CameraEvent::LensSwitched {
            from: LensRole::Wide,
            to: LensRole::Wide,
            elapsed: Duration::ZERO,
            method: crate::lens_status::LensSwitchMethod::Reopened,
        }),
        "движок по-прежнему сообщает о возврате потребителям: {events:?}"
    );
    assert_eq!(lens.rig.fake.open_camera(), Some(camera_id("2")));

    let lines = probe.finish(&path);
    assert!(
        records_with(&lines, "action", "action", "lens_switched").is_empty(),
        "возврат на тот же объектив сменой не считается: {lines:?}"
    );
}

#[test]
fn stream_degradation_lands_in_the_journal_with_the_reason() {
    let probe = JournalProbe::enabled();
    let path = started_path(probe.start_recording());

    let (events, state) = run_degradation(probe.sink());
    let lines = probe.finish(&path);

    let degraded = records_with(&lines, "event", "event", "stream_degraded");
    assert_eq!(degraded.len(), 1, "один откат — одна запись: {lines:?}");
    assert_eq!(degraded[0]["reason"], "frame_rate_not_achievable");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CameraEvent::StreamDegraded { .. })),
        "событие для потребителей осталось"
    );
    assert_eq!(state, "streaming", "после отката поток идёт");
}

#[test]
fn disabled_journal_leaves_engine_events_and_state_unchanged_and_writes_nothing() {
    // Эталон: приёмник по умолчанию (журнала нет вовсе).
    let (reference_events, reference_status) = run_lens_switch(JournalSink::disabled());
    let (reference_degraded_events, reference_state) = run_degradation(JournalSink::disabled());

    // Журнал существует, но выключен: запись не открывается, файлов нет.
    let probe = JournalProbe::new(JournalDesired::disabled());
    assert!(matches!(probe.start_recording(), BeginOutcome::Off));
    let (events, status) = run_lens_switch(probe.sink());
    let (degraded_events, state) = run_degradation(probe.sink());

    assert_eq!(events, reference_events, "события смены объектива те же");
    assert_eq!(status, reference_status, "состояние смены то же");
    assert_eq!(degraded_events, reference_degraded_events, "события отката те же");
    assert_eq!(state, reference_state);
    let files: Vec<_> = std::fs::read_dir(probe.directory.path())
        .expect("каталог читается")
        .collect();
    assert!(files.is_empty(), "выключенный журнал ничего не пишет: {files:?}");
}

/// Метки причин — часть схемы журнала: менять нельзя, поэтому закреплены точными строками.
#[test]
fn configure_failure_labels_are_stable_journal_vocabulary() {
    let backend_failure = crate::backend::BackendFailure {
        operation: "configure",
        code: -1,
        detail: "x".to_owned(),
    };
    let cases = [
        (ConfigureFailure::DeviceDisconnected, "device_disconnected"),
        (not_achievable_60(), "frame_rate_not_achievable"),
        (
            ConfigureFailure::Unsupported(UnsupportedStream::FormatNotOffered {
                format: RawFormat::Raw16,
            }),
            "format_not_offered",
        ),
        (
            ConfigureFailure::Unsupported(UnsupportedStream::ReadoutNotAvailable {
                readout: ReadoutAspect::FourByThree,
            }),
            "readout_not_available",
        ),
        (
            ConfigureFailure::RejectedByHal {
                detail: "STREAM_CONFIGURE_FAIL".to_owned(),
            },
            "rejected_by_hal",
        ),
        (ConfigureFailure::Backend(backend_failure), "backend_failure"),
    ];
    for (failure, label) in cases {
        assert_eq!(failure.journal_label(), label, "{failure:?}");
    }
}
