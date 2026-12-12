//! Метки журнала: каждая причина имеет своё имя, имена не повторяются (инструмент на ПК различает их по строке).

use std::collections::HashSet;

use video_contract::VideoStopReason;

use super::{arm_failure_label, stop_reason_label};
use crate::video_recording::VideoArmFailure;

#[test]
fn every_stop_reason_has_its_own_label() {
    let reasons = [
        VideoStopReason::UserStopped,
        VideoStopReason::LifecycleInterrupted,
        VideoStopReason::ThermalCriticalFinalized,
        VideoStopReason::StorageFullHardStop,
        VideoStopReason::UsbOtgDisconnected,
        VideoStopReason::EncoderOrMuxerError { detail: "x".to_owned() },
        VideoStopReason::CameraStreamError { detail: "x".to_owned() },
    ];
    let labels: HashSet<&str> = reasons
        .iter()
        .map(|reason| stop_reason_label(reason).as_str())
        .collect();
    assert_eq!(labels.len(), reasons.len(), "метки уникальны: {labels:?}");
    assert_eq!(
        stop_reason_label(&VideoStopReason::ThermalCriticalFinalized).as_str(),
        "thermal_critical"
    );
    assert_eq!(
        stop_reason_label(&VideoStopReason::StorageFullHardStop).as_str(),
        "storage_full"
    );
}

#[test]
fn arm_failures_are_told_apart_by_label_not_by_their_text() {
    let failures = [
        VideoArmFailure::CameraNotStreaming,
        VideoArmFailure::RenderTimedOut,
        VideoArmFailure::RenderRejected { detail: "a".to_owned() },
        VideoArmFailure::RenderNotDelivered { detail: "a".to_owned() },
        VideoArmFailure::CameraCommandRejected {
            command: "set",
            detail: "a".to_owned(),
        },
    ];
    let labels: HashSet<&str> = failures
        .iter()
        .map(|failure| arm_failure_label(failure).as_str())
        .collect();
    assert_eq!(labels.len(), failures.len());
    // Подробности (`detail`) в метку не попадают: метка — константа, запись журнала не выделяет память.
    assert_eq!(
        arm_failure_label(&VideoArmFailure::RenderRejected {
            detail: "любой текст".to_owned()
        })
        .as_str(),
        "render_rejected"
    );
}

/// Метки причин неудачного старта — словарь `start_failed.reason`: закреплены точными строками и не повторяются.
#[test]
fn every_start_failure_has_its_own_stable_label() {
    use crate::video_recording::VideoStartFailure;

    let text = || "x".to_owned();
    let cases = [
        (
            VideoStartFailure::UsbStorageMissing { reason: text() },
            "usb_storage_missing",
        ),
        (
            VideoStartFailure::FolderUnavailable { reason: text() },
            "folder_unavailable",
        ),
        (VideoStartFailure::StorageFull, "storage_full"),
        (
            VideoStartFailure::StorageCheckFailed { reason: text() },
            "storage_check_failed",
        ),
        (VideoStartFailure::NotIdle, "not_idle"),
        (VideoStartFailure::EncoderFailed { detail: text() }, "encoder_failed"),
        (
            VideoStartFailure::PreviewChainRejected { detail: text() },
            "preview_chain_rejected",
        ),
        (VideoStartFailure::PreviewNotArmed, "preview_not_armed"),
        (
            VideoStartFailure::PreviewSpecMismatch { detail: text() },
            "preview_spec_mismatch",
        ),
        (
            VideoStartFailure::PreviewArmFailed { detail: text() },
            "preview_arm_failed",
        ),
    ];
    for (failure, label) in &cases {
        assert_eq!(failure.journal_label(), *label, "{failure:?}");
    }
    let unique: HashSet<&str> = cases.iter().map(|(_, label)| *label).collect();
    assert_eq!(unique.len(), cases.len(), "метки уникальны");
}
