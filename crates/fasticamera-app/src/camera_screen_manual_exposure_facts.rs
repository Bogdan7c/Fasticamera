//! Перевод состояния ручной выдержки и ISO из статуса движка в факты экрана (сессия 08e).
//!
//! Экран читает управляющие значения, живые показания последнего кадра HAL и реальный диапазон активной
//! камеры (с потолком `1 s` в фото-превью и длительностью кадра в видео через общий helper движка
//! [`camera_core::usable_manual_exposure_ranges`]).

use camera_contract::capabilities::{CameraCapabilities, FrameDuration};
use camera_contract::control::{ExposureTime, Iso};
use camera_core::{CameraState, CameraStatus, usable_manual_exposure_ranges};
use camera_screen::{ManualExposureFacts, ManualExposureRanges, ManualExposureSupport};

/// Факты ручной выдержки и ISO по текущему снимку движка и возможностям активной камеры.
pub(crate) fn manual_exposure_facts_of(
    status: &CameraStatus,
    active: Option<&CameraCapabilities>,
) -> ManualExposureFacts {
    let controls = status.three_a.controls;
    let streaming = matches!(status.state, CameraState::Streaming { .. });
    let last = if streaming { status.three_a.last_result } else { None };
    let live_shutter = last
        .and_then(|result| result.exposure_time)
        .and_then(|duration| ExposureTime::new(duration).ok());
    let live_iso = last
        .and_then(|result| result.sensitivity_iso)
        .and_then(|iso| Iso::new(iso).ok());

    let stream_frame_duration = match &status.state {
        CameraState::Streaming { stream } => stream.stream.frame_rate.frame_duration(),
        CameraState::Configuring { stream } => stream.frame_rate.frame_duration(),
        _ => FrameDuration::from_nanos(0),
    };
    let support = support_of(status, active, stream_frame_duration);

    ManualExposureFacts {
        shutter_control: controls.shutter,
        iso_control: controls.iso,
        live_shutter,
        live_iso,
        support,
    }
}

fn support_of(
    status: &CameraStatus,
    active: Option<&CameraCapabilities>,
    stream_frame_duration: FrameDuration,
) -> ManualExposureSupport {
    let Some(capabilities) = active else {
        return ManualExposureSupport::Unavailable;
    };
    let Some((iso_range, shutter_range)) = usable_manual_exposure_ranges(
        capabilities,
        stream_frame_duration,
        status.three_a.profile,
        status.three_a.photo_manual_max_shutter,
    ) else {
        return ManualExposureSupport::Unavailable;
    };
    let (Ok(min_shutter), Ok(max_shutter), Ok(min_iso), Ok(max_iso)) = (
        ExposureTime::new(shutter_range.shortest),
        ExposureTime::new(shutter_range.longest.max(shutter_range.shortest)),
        Iso::new(iso_range.min),
        Iso::new(iso_range.max.max(iso_range.min)),
    ) else {
        return ManualExposureSupport::Unavailable;
    };
    ManualExposureSupport::Supported(ManualExposureRanges {
        min_shutter,
        max_shutter,
        min_iso,
        max_iso,
    })
}
