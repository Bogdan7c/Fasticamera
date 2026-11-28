//! Экспозиция кадра для замера AE: «выдержка × ISO» и метка запроса — обе из результата, спаренного с этим
//! кадром (14q, решение 344).
//!
//! Правило то же, что у произведения (инвариант 1 замера): подставлять значения соседнего кадра, последнего
//! запроса или указания движка нельзя. Указание движка несёт ПОСЛЕДНЮЮ компенсацию, а кадр снят на 7–8 кадров
//! раньше — с ней правило «вверх нельзя» запирало бы экспозицию после смены EV.

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::exposure_stamp::FrameExposureStamp;
use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use scene_estimation::exposure::{FrameExposure, SkippedMeasurement};

/// Метка экспозиции запроса этого кадра из спаренного результата; пары нет — `Lost`.
pub fn frame_exposure_stamp(passport: &RawFramePassport) -> FrameExposureStamp {
    match &passport.capture {
        FrameCaptureMeta::Paired(details) => details.result.three_a.exposure_stamp,
        FrameCaptureMeta::Missing { .. } => FrameExposureStamp::Lost,
    }
}

/// Экспозиция кадра для замера или причина пропуска: сначала нужна пара (произведение), потом её метка.
/// Причины не сливаются: «нет пары» — дефект спаривания, «нет метки» — бэкенд не вернул метку запроса.
pub fn metered_frame_exposure(
    product: Option<ExposureProduct>,
    stamp: FrameExposureStamp,
) -> Result<FrameExposure, SkippedMeasurement> {
    let product = product.ok_or(SkippedMeasurement::NoPairedExposure)?;
    let stamp = stamp.stamp().ok_or(SkippedMeasurement::NoExposureStamp)?;
    Ok(FrameExposure { product, stamp })
}

#[cfg(test)]
#[path = "frame_exposure_tests.rs"]
mod tests;
