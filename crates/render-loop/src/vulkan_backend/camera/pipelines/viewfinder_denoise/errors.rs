//! Перевод ошибок нижних слоёв в ошибку переднего прохода видоискателя.

use denoise_vulkan::FusedCreateError;
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::ViewfinderError;

pub(super) fn map_quality_error(error: QualityError) -> ViewfinderError {
    match error {
        QualityError::Gpu(gpu) => ViewfinderError::Gpu(gpu),
        other => ViewfinderError::InvalidConfig {
            what: other.to_string(),
        },
    }
}

pub(super) fn map_create_error(error: FusedCreateError) -> ViewfinderError {
    match error {
        FusedCreateError::Gpu(gpu) => ViewfinderError::Gpu(gpu),
        FusedCreateError::RawConfig(vf) => vf,
        FusedCreateError::Quality(q) => map_quality_error(q),
        other => ViewfinderError::InvalidConfig {
            what: other.to_string(),
        },
    }
}
