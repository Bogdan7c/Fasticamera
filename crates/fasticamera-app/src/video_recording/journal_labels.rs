//! Метки причин для журнала «чёрный ящик»: свои типы причин рекордер переводит в короткие `snake_case` константы
//! сам (журнал устройства систем не знает). Метка — `&'static str`: запись журнала не выделяет память.
//!
//! Набор значений (его читает инструмент на ПК, менять осторожно):
//! * `arm_failed.reason`: `stabilization_unavailable_for_format`, `camera_not_streaming`, `camera_command_rejected`,
//!   `camera_mode_timeout`, `three_a_profile_timeout`, `pool_demand_rejected`, `render_not_delivered`,
//!   `render_rejected`, `render_timed_out`;
//! * `auto_stop.reason`: `user_stopped`, `lifecycle_interrupted`, `thermal_critical`, `storage_full`,
//!   `usb_otg_disconnected`, `encoder_or_muxer_error`, `camera_stream_error`.

use frame_journal::record::StaticLabel;
use video_contract::VideoStopReason;

use super::arming::VideoArmFailure;

/// Метка причины отказа взвода превью.
pub fn arm_failure_label(failure: &VideoArmFailure) -> StaticLabel {
    StaticLabel::new(match failure {
        VideoArmFailure::StabilizationUnavailableForFormat { .. } => "stabilization_unavailable_for_format",
        VideoArmFailure::CameraNotStreaming => "camera_not_streaming",
        VideoArmFailure::CameraCommandRejected { .. } => "camera_command_rejected",
        VideoArmFailure::CameraModeTimeout { .. } => "camera_mode_timeout",
        VideoArmFailure::ThreeAProfileTimeout { .. } => "three_a_profile_timeout",
        VideoArmFailure::PoolDemandRejected { .. } => "pool_demand_rejected",
        VideoArmFailure::RenderNotDelivered { .. } => "render_not_delivered",
        VideoArmFailure::RenderRejected { .. } => "render_rejected",
        VideoArmFailure::RenderTimedOut => "render_timed_out",
    })
}

/// Метка причины остановки записи (для `auto_stop`).
pub fn stop_reason_label(reason: &VideoStopReason) -> StaticLabel {
    StaticLabel::new(match reason {
        VideoStopReason::UserStopped => "user_stopped",
        VideoStopReason::LifecycleInterrupted => "lifecycle_interrupted",
        VideoStopReason::ThermalCriticalFinalized => "thermal_critical",
        VideoStopReason::StorageFullHardStop => "storage_full",
        VideoStopReason::UsbOtgDisconnected => "usb_otg_disconnected",
        VideoStopReason::EncoderOrMuxerError { .. } => "encoder_or_muxer_error",
        VideoStopReason::CameraStreamError { .. } => "camera_stream_error",
    })
}

#[cfg(test)]
#[path = "journal_labels_tests.rs"]
mod tests;
