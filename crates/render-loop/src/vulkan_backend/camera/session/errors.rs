//! Ошибки создания и исполнения кадра `CameraSession` (вынесено из `session.rs`).

use gpu_vulkan::error::GpuError;
use gpu_vulkan::swapchain::SwapchainError;

use super::super::CameraImportError;
use super::super::exposure::AutoExposureSetupError;
use super::super::viewfinder_stats::ViewfinderStats;

/// Почему кадр камеры не нарисован.
#[derive(Debug)]
pub enum CameraDrawError {
    /// Не удалось записать отладочную мозаику или чёрный кадр (проверка до записи команд).
    Record(GpuError),
    /// Ошибка показа/сабмита цели.
    Swapchain(SwapchainError),
}

/// Ошибка подготовки нового кадра (причина уже в тексте).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct NewFrameError(pub(super) String);

impl From<CameraImportError> for NewFrameError {
    fn from(error: CameraImportError) -> Self {
        Self(error.to_string())
    }
}

/// Отказ создания сессии: причина и статистика видоискателя, которую надо вернуть владельцу.
pub struct CameraSessionFailure {
    /// Почему сессия не создана.
    pub error: CameraSessionError,
    /// Статистика видоискателя (владелец — бэкенд).
    pub viewfinder: ViewfinderStats,
}

/// Не удалось создать сессию показа камеры.
#[derive(Debug, thiserror::Error)]
pub enum CameraSessionError {
    /// Фабрика импортёра отказала.
    #[error("импортёр кадров камеры: {0}")]
    Importer(CameraImportError),
    /// Экспортируемый семафор не создан.
    #[error("экспортируемый семафор release-fence: {0}")]
    ExportSemaphore(GpuError),
    /// Настройки AWB отвергнуты.
    #[error(transparent)]
    WhiteBalance(#[from] super::super::white_balance::WhiteBalanceSetupError),
    /// Настройки AE отвергнуты.
    #[error(transparent)]
    AutoExposure(#[from] AutoExposureSetupError),
    /// Период статистики кадра нулевой (конфиг должен был отвергнуть это при старте).
    #[error("viewfinder.auto_exposure.statistics_every_n_frames должен быть не меньше 1")]
    StatisticsPeriod,
}
