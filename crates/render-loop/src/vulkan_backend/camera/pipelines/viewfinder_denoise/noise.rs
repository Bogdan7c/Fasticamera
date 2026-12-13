//! Разрешение модели шума и экспозиции кадра для шумодава видоискателя.

use std::sync::Arc;

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use denoise_model::{FrameExposure, NoiseThresholds};
use noise_model::{
    DeviceNoiseTable, FrameNoiseFacts, NoModelReason, NoiseModelOutcome, NoiseModelProvenance, NoiseModelSource,
    ProfilePlausibility,
};

/// Разрешает пороги модели шума по таблице устройства (приоритетно) или встроенному DNG-профилю кадра.
pub(in crate::vulkan_backend::camera) fn resolve_noise_thresholds_with_table(
    noise_table: Option<&Arc<DeviceNoiseTable>>,
    passport: &RawFramePassport,
) -> NoiseThresholds {
    NoiseThresholds::from_outcome(resolve_noise_outcome_with_table(noise_table, passport))
}

/// Тот же выбор модели, но с исходом целиком: журнал называет источник модели (таблица устройства или профиль
/// телефона), а пороги шумодава его не помнят.
pub(in crate::vulkan_backend::camera) fn resolve_noise_outcome_with_table(
    noise_table: Option<&Arc<DeviceNoiseTable>>,
    passport: &RawFramePassport,
) -> NoiseModelOutcome {
    let (iso, phone_profile) = match &passport.capture {
        FrameCaptureMeta::Paired(details) => {
            let Some(iso) = details.result.sensitivity_iso else {
                return NoiseModelOutcome::Unavailable(NoModelReason::ProfileAbsent);
            };
            (iso, details.color.noise_profile.as_ref())
        }
        FrameCaptureMeta::Missing { .. } => {
            return NoiseModelOutcome::Unavailable(NoModelReason::ProfileAbsent);
        }
    };
    let facts = FrameNoiseFacts {
        camera: &passport.stream.camera,
        iso,
        phone_profile,
    };
    match noise_table {
        Some(table) => match NoiseModelSource::DeviceTable(Arc::clone(table)).resolve(&facts) {
            ready @ NoiseModelOutcome::Ready { .. } => ready,
            NoiseModelOutcome::Unavailable(NoModelReason::CameraNotInTable) => {
                NoiseModelSource::PhoneProfile(ProfilePlausibility::default()).resolve(&facts)
            }
            other => other,
        },
        None => NoiseModelSource::PhoneProfile(ProfilePlausibility::default()).resolve(&facts),
    }
}

/// Откуда взята готовая модель шума (`None` — модели нет).
pub(in crate::vulkan_backend::camera) fn provenance_of(outcome: &NoiseModelOutcome) -> Option<NoiseModelProvenance> {
    match outcome {
        NoiseModelOutcome::Ready { provenance, .. } => Some(*provenance),
        NoiseModelOutcome::Unavailable(_) => None,
    }
}

pub(in crate::vulkan_backend::camera) fn resolve_frame_exposure(passport: &RawFramePassport) -> FrameExposure {
    match &passport.capture {
        FrameCaptureMeta::Paired(details) => match (details.result.exposure_time, details.result.sensitivity_iso) {
            (Some(exposure_time), Some(sensitivity_iso)) => FrameExposure::from_result(exposure_time, sensitivity_iso),
            _ => FrameExposure::Unreported,
        },
        FrameCaptureMeta::Missing { .. } => FrameExposure::Unreported,
    }
}
