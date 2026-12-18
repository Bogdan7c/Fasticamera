//! Уровневые настройки в `Fatal`: пауза потока и защита от мерцания принимаются без камеры и действуют
//! на первый запрос после восстановления (иначе выбор человека молча расходится с движком).

use std::time::Duration;

use camera_contract::availability::CameraUnavailableReason;
use camera_contract::three_a::{FlickerProtectionSetting, MainsFrequency};

use super::*;
use crate::backend::{DeviceErrorKind, OpenFailure};
use crate::streaming_pause::StreamingPause;

const PROTECT_60: FlickerProtectionSetting = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);

/// Стенд, доведённый до `RecoveryExhausted` (одна попытка и та неудачная).
fn fatal_rig() -> Rig {
    let mut config = CameraEngineConfig::default();
    config.recovery.max_consecutive_attempts = 1;
    let mut rig = Rig::with_config(config, AppPresence::Foreground);
    rig.start_streaming_on_wide();
    rig.fake.fail_current_device(DeviceErrorKind::CameraDevice);
    rig.pump();
    rig.fake.push_open_result(Err(OpenFailure::Unavailable {
        reason: CameraUnavailableReason::DeviceFailure,
    }));
    rig.advance(Duration::from_millis(200));
    assert!(matches!(
        rig.state(),
        CameraState::Error {
            error: CameraError::Fatal {
                cause: FatalCause::RecoveryExhausted { .. }
            }
        }
    ));
    rig
}

fn foreground_again(rig: &mut Rig) {
    assert_eq!(rig.send(CameraCommand::EnterBackground), CommandOutcome::Accepted);
    assert_eq!(rig.send(CameraCommand::EnterForeground), CommandOutcome::Accepted);
}

#[test]
fn flicker_protection_chosen_in_fatal_reaches_the_first_request_after_recovery() {
    let mut rig = fatal_rig();
    assert_eq!(
        rig.send(CameraCommand::SetFlickerProtection { setting: PROTECT_60 }),
        CommandOutcome::Accepted
    );
    foreground_again(&mut rig);
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(rig.fake.flicker_protection(), Some(PROTECT_60));
}

#[test]
fn streaming_pause_chosen_in_fatal_keeps_the_recovered_camera_without_a_repeating_request() {
    let mut rig = fatal_rig();
    assert_eq!(
        rig.send(CameraCommand::SetStreamingPause {
            pause: StreamingPause::Paused
        }),
        CommandOutcome::Accepted
    );
    foreground_again(&mut rig);
    assert!(!rig.fake.is_repeating(), "пауза выбрана до восстановления");
    assert_eq!(
        rig.send(CameraCommand::SetStreamingPause {
            pause: StreamingPause::Running
        }),
        CommandOutcome::Accepted
    );
    assert!(rig.fake.is_repeating());
}

#[test]
fn other_commands_are_still_rejected_in_fatal() {
    let mut rig = fatal_rig();
    assert_eq!(
        rig.send(CameraCommand::StopStreaming),
        CommandOutcome::InvalidState(crate::command::InvalidStateReason::EngineFailed)
    );
}

#[test]
fn restart_stream_is_refused_in_fatal_and_does_not_touch_the_backend() {
    let mut rig = fatal_rig();
    rig.fake.take_calls();
    assert_eq!(
        rig.send(CameraCommand::RestartStream),
        CommandOutcome::InvalidState(crate::command::InvalidStateReason::EngineFailed)
    );
    assert!(rig.fake.take_calls().is_empty());
    assert_eq!(rig.engine.status().counters.stream_restarts, 0);
}
