//! `RestartStream`: пересоздание сессии при неизменном желаемом (E100: решение о CPU-чтении потока
//! принимается при его создании). Все тесты — на fake-бэкенде движка.

use std::time::Duration;

use camera_contract::availability::CameraUnavailableReason;
use camera_contract::dual_cam::{DualCamCommandRequest, DualCamPhase};
use camera_contract::fixtures::camera_id;
use camera_contract::flash::VideoRecordingActivity;
use camera_contract::geometry::PixelSize;

use super::lens_support::LensRig;
use super::standby_support::*;
use super::*;
use crate::command::InvalidStateReason;

fn send_recording(rig: &mut Rig, activity: VideoRecordingActivity) {
    rig.send(CameraCommand::SetVideoRecordingActivity { activity });
}

#[test]
fn restart_rebuilds_the_session_on_the_same_open_device_and_leaves_desired_untouched() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    let before = rig.engine.status();
    let session_before = rig.fake.current_session_generation().expect("сессия есть");

    assert_eq!(rig.send(CameraCommand::RestartStream), CommandOutcome::Accepted);

    // Устройство не переоткрывалось, пересобрана только сессия и запрос.
    assert_eq!(
        call_names(&rig.fake.take_calls()),
        vec!["close_session", "configure_session", "set_repeating_request"]
    );
    let after = rig.engine.status();
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(after.counters.devices_opened, before.counters.devices_opened);
    assert_eq!(
        after.counters.sessions_configured,
        before.counters.sessions_configured + 1
    );
    assert_eq!(after.counters.stream_restarts, 1);
    assert_ne!(
        rig.fake.current_session_generation().expect("новая сессия"),
        session_before,
        "сессия должна быть другой, а не прежней"
    );
    // Поток тот же: ни режима, ни камеры никто не менял.
    assert_eq!(after.configured, before.configured);
    // Желаемое не изменилось: повтор тех же команд — «уже так».
    assert_eq!(
        rig.send(CameraCommand::Configure { mode: mode_raw10_60() }),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(
        rig.send(CameraCommand::StartStreaming {
            intent: camera_contract::control::CaptureIntent::Preview
        }),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(
        rig.send(CameraCommand::Open { target: wide() }),
        CommandOutcome::AlreadyInState
    );
}

#[test]
fn restart_shows_one_reconfiguring_and_reports_configured_stream_before_streaming() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    rig.send(CameraCommand::RestartStream);
    let events = rig.fresh_events();
    assert_eq!(state_names(&events), vec!["reconfiguring", "streaming"]);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CameraEvent::StreamConfigured { .. })),
        "новая сессия объявлена событием"
    );
}

#[test]
fn restart_is_answered_before_the_backend_is_touched_and_reported_by_name() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    rig.send(CameraCommand::RestartStream);
    let handled = rig.fresh_events().into_iter().find_map(|event| match event {
        CameraEvent::CommandHandled { name, outcome, .. } => Some((name, outcome)),
        _ => None,
    });
    assert_eq!(handled, Some(("restart_stream", CommandOutcome::Accepted)));
}

#[test]
fn restart_on_a_closed_camera_has_nothing_to_restart_and_touches_no_backend() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.send(CameraCommand::RestartStream),
        CommandOutcome::InvalidState(InvalidStateReason::NothingToRestart)
    );
    assert!(rig.fake.take_calls().is_empty(), "камера закрыта — бэкенд не трогаем");
    assert_eq!(rig.engine.status().counters.stream_restarts, 0);
}

#[test]
fn restart_after_close_and_in_background_has_nothing_to_restart() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    rig.send(CameraCommand::EnterBackground);
    rig.fake.take_calls();
    assert_eq!(
        rig.send(CameraCommand::RestartStream),
        CommandOutcome::InvalidState(InvalidStateReason::NothingToRestart),
        "в фоне камера отпущена"
    );
    rig.send(CameraCommand::EnterForeground);
    assert_eq!(rig.state_name(), "streaming");
    rig.send(CameraCommand::Close);
    rig.fake.take_calls();
    assert_eq!(
        rig.send(CameraCommand::RestartStream),
        CommandOutcome::InvalidState(InvalidStateReason::NothingToRestart),
        "после Close желаемого нет"
    );
    assert!(rig.fake.take_calls().is_empty());
}

#[test]
fn restart_with_open_device_but_no_mode_has_nothing_to_restart() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.send(CameraCommand::Open { target: wide() }),
        CommandOutcome::Accepted
    );
    rig.fake.take_calls();
    assert_eq!(
        rig.send(CameraCommand::RestartStream),
        CommandOutcome::InvalidState(InvalidStateReason::NothingToRestart)
    );
    assert!(rig.fake.take_calls().is_empty());
}

#[test]
fn restart_is_forbidden_during_recording_and_allowed_after_it() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    send_recording(&mut rig, VideoRecordingActivity::Active);
    rig.fake.take_calls();
    let session_during_recording = rig.fake.current_session_generation();

    assert_eq!(
        rig.send(CameraCommand::RestartStream),
        CommandOutcome::InvalidState(InvalidStateReason::RestartForbiddenDuringRecording)
    );
    assert!(
        !call_names(&rig.fake.take_calls()).contains(&"close_session"),
        "запись идёт — сессию не трогаем"
    );
    assert_eq!(rig.fake.current_session_generation(), session_during_recording);
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(rig.engine.status().counters.stream_restarts, 0);

    send_recording(&mut rig, VideoRecordingActivity::Inactive);
    assert_eq!(rig.send(CameraCommand::RestartStream), CommandOutcome::Accepted);
    assert_eq!(rig.engine.status().counters.stream_restarts, 1);
}

#[test]
fn restart_that_loses_the_device_reports_failure_through_events_and_recovers_with_the_same_desired() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    // Устройство вытеснили посреди новой настройки сессии.
    rig.fake.push_disconnect_during_configure();

    // Команда принята (итог публикуется до действий), а сбой виден по обычным событиям и состоянию.
    assert_eq!(rig.send(CameraCommand::RestartStream), CommandOutcome::Accepted);
    let events = rig.fresh_events();
    assert!(events.contains(&CameraEvent::Unavailable {
        reason: CameraUnavailableReason::Evicted
    }));
    assert_ne!(rig.state_name(), "streaming");

    // Желаемое сохранено: камера поднимается тем же потоком.
    rig.fake.take_calls();
    rig.feed(BackendEvent::CameraAvailability {
        camera: camera_id("2"),
        availability: crate::backend::CameraAvailability::Available,
    });
    rig.advance(Duration::from_secs(10));
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(
        rig.engine
            .status()
            .configured
            .map(|configured| configured.stream.raw_format),
        Some(camera_contract::raw_format::RawFormat::Raw10)
    );
}

#[test]
fn restart_rejected_by_hal_drops_the_stream_mode_like_any_failed_configuration() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    rig.fake
        .push_configure_failure(crate::backend::ConfigureFailure::RejectedByHal {
            detail: "тест".to_owned(),
        });
    assert_eq!(rig.send(CameraCommand::RestartStream), CommandOutcome::Accepted);
    let events = rig.fresh_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CameraEvent::StreamConfigurationFailed { .. })),
        "отказ HAL — обычное событие отказа настройки: {events:?}"
    );
    assert_eq!(rig.state_name(), "opened");
}

#[test]
fn restart_recreates_warm_standby_streams_and_keeps_the_demand() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    rig.wheel_at(1.0);
    rig.make_standby_ready(0);
    rig.lens.rig.fresh_events();
    rig.calls();

    assert_eq!(
        rig.lens.rig.send(CameraCommand::RestartStream),
        CommandOutcome::Accepted
    );

    let calls = rig.calls();
    let position = |name: &str| calls.iter().position(|call| *call == name);
    assert!(
        position("close_standby") < position("close_session"),
        "тёплые закрываются раньше основной: {calls:?}"
    );
    assert!(
        position("close_session") < position("open_standby_device"),
        "тёплая поднимается заново после основной: {calls:?}"
    );
    assert!(
        rig.lens.rig.fake.standby_camera(slot(0)).is_some(),
        "спрос сохранён, тёплая снова открыта"
    );
}

#[test]
fn restart_recreates_the_dual_cam_secondary_stream() {
    let mut lens = LensRig::streaming_on_wide();
    lens.rig.send(CameraCommand::SetDualCam {
        request: DualCamCommandRequest::Active {
            preferred_front_size: Some(PixelSize {
                width: 2304,
                height: 1728,
            }),
            max_fps: 30,
        },
    });
    lens.rig.fake.complete_secondary_frames();
    lens.rig.pump();
    assert_eq!(lens.rig.engine.status().dual_cam.phase, DualCamPhase::Streaming);
    let opened_before = lens.rig.engine.status().dual_cam.open_count;
    lens.rig.fake.take_calls();

    assert_eq!(lens.rig.send(CameraCommand::RestartStream), CommandOutcome::Accepted);

    let calls = call_names(&lens.rig.fake.take_calls());
    assert!(calls.contains(&"close_secondary"), "вторичная закрыта: {calls:?}");
    assert!(calls.contains(&"open_secondary_device"), "и открыта заново: {calls:?}");
    assert_eq!(lens.rig.fake.secondary_camera(), Some(camera_id("1")));
    assert_eq!(lens.rig.engine.status().dual_cam.open_count, opened_before + 1);
}
