//! Тёплая пауза потока (решение 350): страница настроек открыта, повторяющегося запроса нет, а устройство
//! и сессия живут. Проверяется поведение камеры целиком: что получил бэкенд, что осталось открытым и что
//! снова пошло кадрами после снятия паузы.

use camera_contract::ids::LensRole;
use camera_contract::three_a::{AeAfLock, PointOfInterest};
use camera_contract::white::WhiteTransition;

use super::lens_support::LensRig;
use super::standby_support::*;
use super::three_a_support::*;
use super::white_support::*;
use super::*;
use crate::lens_status::LensSwitchState;
use crate::streaming_pause::StreamingPause;

fn pause(rig: &mut Rig, pause: StreamingPause) -> CommandOutcome {
    rig.send(CameraCommand::SetStreamingPause { pause })
}

fn status_pause(rig: &Rig) -> StreamingPause {
    rig.engine.status().streaming_pause
}

#[test]
fn pause_stops_only_the_repeating_request_and_resume_restarts_the_same_intent_on_the_same_device() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    // Намерение не «Preview по умолчанию»: оно должно вернуться именно таким.
    assert_eq!(
        rig.send(CameraCommand::StartStreaming {
            intent: CaptureIntent::VideoRecord
        }),
        CommandOutcome::Accepted
    );
    let device = rig.fake.current_device_generation();
    let session = rig.fake.current_session_generation();
    rig.fake.take_calls();

    assert_eq!(pause(&mut rig, StreamingPause::Paused), CommandOutcome::Accepted);
    assert_eq!(
        call_names(&rig.fake.take_calls()),
        ["stop_repeating"],
        "ни close, ни open"
    );
    assert!(rig.fake.is_device_open() && rig.fake.is_session_configured());
    assert!(!rig.fake.is_repeating(), "кадров нет");
    assert_eq!(rig.state_name(), "opened");
    assert_eq!(status_pause(&rig), StreamingPause::Paused);

    assert_eq!(pause(&mut rig, StreamingPause::Running), CommandOutcome::Accepted);
    assert_eq!(call_names(&rig.fake.take_calls()), ["set_repeating_request"]);
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(
        rig.fake.repeating_request().map(|(intent, _)| intent),
        Some(CaptureIntent::VideoRecord),
        "то же намерение потока"
    );
    assert_eq!(
        rig.fake.current_device_generation(),
        device,
        "устройство не переоткрывалось"
    );
    assert_eq!(
        rig.fake.current_session_generation(),
        session,
        "сессия не пересоздавалась"
    );
    assert_eq!(status_pause(&rig), StreamingPause::Running);
}

#[test]
fn repeating_the_same_pause_value_is_already_in_state_and_calls_nothing() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    assert_eq!(
        pause(&mut rig, StreamingPause::Running),
        CommandOutcome::AlreadyInState,
        "паузы не было"
    );
    assert_eq!(pause(&mut rig, StreamingPause::Paused), CommandOutcome::Accepted);
    rig.fake.take_calls();
    assert_eq!(pause(&mut rig, StreamingPause::Paused), CommandOutcome::AlreadyInState);
    assert!(rig.fake.take_calls().is_empty());
    assert_eq!(status_pause(&rig), StreamingPause::Paused);
}

#[test]
fn a_pause_set_in_the_background_keeps_the_camera_silent_after_the_app_returns_until_resumed() {
    let mut rig = Rig::with_config(CameraEngineConfig::default(), AppPresence::Background);
    assert_eq!(pause(&mut rig, StreamingPause::Paused), CommandOutcome::Accepted);
    assert!(rig.fake.take_calls().is_empty(), "камеры нет — бэкенду нечего делать");
    rig.send(CameraCommand::Open { target: wide() });
    rig.send(CameraCommand::Configure { mode: mode_raw10_60() });
    rig.send(CameraCommand::StartStreaming {
        intent: CaptureIntent::Preview,
    });

    assert_eq!(rig.send(CameraCommand::EnterForeground), CommandOutcome::Accepted);
    assert_eq!(
        call_names(&rig.fake.take_calls()),
        ["open_device", "configure_session"],
        "камера открылась, но запроса нет"
    );
    assert!(rig.fake.is_device_open() && rig.fake.is_session_configured() && !rig.fake.is_repeating());
    assert_eq!(rig.state_name(), "opened");

    assert_eq!(pause(&mut rig, StreamingPause::Running), CommandOutcome::Accepted);
    assert_eq!(call_names(&rig.fake.take_calls()), ["set_repeating_request"]);
    assert_eq!(rig.state_name(), "streaming");
}

#[test]
fn the_pause_survives_close_because_the_screen_owns_it() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    pause(&mut rig, StreamingPause::Paused);
    assert_eq!(rig.send(CameraCommand::Close), CommandOutcome::Accepted);
    assert_eq!(status_pause(&rig), StreamingPause::Paused, "Close паузу не снимает");
    // Камеру желают заново: она открывается, но пауза всё ещё держит запрос.
    rig.send(CameraCommand::Open { target: wide() });
    rig.send(CameraCommand::Configure { mode: mode_raw10_60() });
    rig.send(CameraCommand::StartStreaming {
        intent: CaptureIntent::Preview,
    });
    assert!(rig.fake.is_device_open() && rig.fake.is_session_configured());
    assert!(!rig.fake.is_repeating());
    assert_eq!(rig.state_name(), "opened");
}

#[test]
fn pause_ends_the_neighbour_warm_demand_and_resume_gives_back_the_last_demand() {
    let mut rig = StandbyRig::streaming_on_wide(StandbyRigSetup::default());
    rig.wheel_at(1.0);
    rig.make_standby_ready(0);
    assert_eq!(rig.slot_state(0), crate::standby_status::StandbySlotState::Ready);
    rig.calls();

    assert_eq!(
        pause(&mut rig.lens.rig, StreamingPause::Paused),
        CommandOutcome::Accepted
    );
    let calls = rig.calls();
    assert!(calls.contains(&"close_standby"), "тёплая закрыта: {calls:?}");
    assert!(!calls.contains(&"close_device"), "основная не закрывалась: {calls:?}");
    assert_eq!(rig.lens.rig.fake.open_camera(), Some(wide_id()));
    assert!(
        rig.standby()
            .slots
            .iter()
            .all(|slot| slot.state == crate::standby_status::StandbySlotState::Idle),
        "ни одна ячейка не держит камеру"
    );

    assert_eq!(
        pause(&mut rig.lens.rig, StreamingPause::Running),
        CommandOutcome::Accepted
    );
    let calls = rig.calls();
    assert!(
        calls.contains(&"open_standby_device"),
        "спрос из последнего намерения (колесо открыто) вернулся: {calls:?}"
    );
}

#[test]
fn a_lens_switch_requested_during_the_pause_streams_nothing_until_resume_and_then_the_new_lens_streams() {
    let mut lens = LensRig::streaming_on_wide();
    pause(&mut lens.rig, StreamingPause::Paused);
    lens.rig.fake.take_calls();

    assert_eq!(
        lens.rig.send(CameraCommand::SwitchTo {
            role: LensRole::UltraWide
        }),
        CommandOutcome::Accepted
    );
    assert!(
        !lens.rig.fake.is_repeating(),
        "пока пауза, поток не идёт и на новой камере"
    );
    assert_ne!(lens.rig.state_name(), "streaming");
    assert!(
        !call_names(&lens.rig.fake.take_calls()).contains(&"set_repeating_request"),
        "запроса не было"
    );

    pause(&mut lens.rig, StreamingPause::Running);
    assert_eq!(lens.rig.state_name(), "streaming");
    assert_eq!(
        lens.rig.fake.open_camera(),
        Some(ultra_wide_id()),
        "стримит новая камера"
    );
    lens.frames(3);
    assert_eq!(
        lens.switch_state(),
        LensSwitchState::Steady {
            role: LensRole::UltraWide
        }
    );
}

#[test]
fn frame_pacing_statistics_do_not_record_the_pause_as_one_giant_gap() {
    let mut lens = LensRig::streaming_on_wide();
    assert_eq!(lens.rig.engine.status().stream.results_completed, 3);

    pause(&mut lens.rig, StreamingPause::Paused);
    assert_eq!(
        lens.rig.engine.status().stream.results_completed,
        0,
        "темп начинается заново"
    );
    // Пауза длится долго: часы идут, кадров нет.
    lens.rig.advance(Duration::from_secs(60));
    pause(&mut lens.rig, StreamingPause::Running);
    lens.frames(3);

    let stream = lens.rig.engine.status().stream;
    assert_eq!(stream.results_completed, 3);
    assert_eq!(stream.gaps, 0, "минута паузы не стала пропуском кадров");
    assert_eq!(stream.frames_missed_in_gaps, 0);
}

#[test]
fn pause_leaves_the_white_the_tap_point_and_the_lock_exactly_as_they_were() {
    let (mut rig, outside) = white_rig_streaming();
    assert_eq!(
        rig.send(CameraCommand::SetWhite {
            setting: setting(4_300.0, -0.006),
            transition: WhiteTransition::Immediate,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::LockFocusAndExposureAt { point: center() }),
        CommandOutcome::Accepted
    );
    let held = rig.held();
    let directive = outside.directive();
    let three_a = rig.engine.status().three_a;
    let (point, lock) = (three_a.point, three_a.lock);
    assert!(matches!(point, PointOfInterest::Point { .. }) && lock == AeAfLock::Locked);

    pause(&mut rig, StreamingPause::Paused);
    assert_eq!(rig.held(), held, "белая на паузе та же");
    assert_eq!(
        outside.directive(),
        directive,
        "рендер не получил нового указания белой"
    );
    pause(&mut rig, StreamingPause::Running);

    let after = rig.engine.status().three_a;
    assert_eq!(
        (after.point, after.lock),
        (point, lock),
        "точка и блокировка пережили паузу"
    );
    assert_eq!(rig.held(), held);
    assert_eq!(outside.directive(), directive);
}
