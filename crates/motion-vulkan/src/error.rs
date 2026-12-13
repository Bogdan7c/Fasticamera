//! Типизированные ошибки GPU-совмещения по картинке.

use camera_motion::ImageFailure;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::saturation::RawFrameError;

/// Ошибка создания или запуска GPU-совмещения.
#[derive(Debug, thiserror::Error)]
pub enum MotionVulkanError {
    /// Отказ логики совмещения или настроек из `camera-motion`.
    #[error("совмещение по картинке: {0:?}")]
    Align(ImageFailure),
    /// Настройки пирамиды выходят за пределы GPU-исполнителя (например, > 8 уровней).
    #[error("неподдерживаемое число уровней пирамиды {levels} (поддерживается 1..=8)")]
    UnsupportedLevelCount { levels: u32 },
    /// Несовместимая геометрия входного буфера мозаики.
    #[error("входной буфер мозаики {what}")]
    InvalidInputLayout { what: String },
    /// Копию результатов плиток для журнала просили, а буферы копии не подготовлены
    /// (`InlineAlignmentSession::prepare_tile_results` не вызывали): копия на этой записи не снята.
    #[error("буферы копии результатов плиток не подготовлены (слот {slot})")]
    TileCopyNotPrepared { slot: usize },
    /// Ошибка работы с Vulkan.
    #[error("Vulkan: {0}")]
    Gpu(#[from] GpuError),
    /// Ошибка синтетического RAW10-кадра стенда.
    #[error("кадр стенда: {0}")]
    RawFrame(#[from] RawFrameError),
}
