//! Словарь недоступности сводок шейдеров: какая стадия и почему сводки нет, хотя слой включён.
//!
//! Общий для стадий `video_tail`, `video_warp`, `front_levels` и четырёх стадий шумодава (`denoise_*`): владельцы стадий (видеоцепочка, передний проход, шумодав) называют
//! причину этим типом, журнал переводит её в метки события `shader_summary_unavailable`. Журнал только наблюдает:
//! недоступная сводка никогда не отказывает шагу.

/// Стадия, у которой сводки нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum SummaryStage {
    /// Хвост видеоцепочки (поля `video_tail`, слой «Обработка и зум»).
    VideoTail,
    /// Тот же проход хвоста, поля варпа (запись `video_warp`, слой «Стабилизация и гироскоп»). Сборка близнецов и
    /// отказы чтения — общие с `VideoTail` и сообщаются как `VideoTail`; эта стадия называет запись при отдаче.
    VideoWarp,
    /// Уровни: передний проход или первый проход шумодава.
    FrontLevels,
    /// Плитки статистики автоматики (запись `ae_tiles`, слой «Exposure»).
    AeTiles,
    /// Поиск горячих пикселей шумодава (слой «Denoise & Motion»).
    DenoiseHot,
    /// Обновление опорной памяти шумодава (слой «Denoise & Motion»).
    DenoiseTemporal,
    /// Выдача очищенной картинки из памяти шумодава (слой «Denoise & Motion»).
    DenoiseReadout,
    /// Пространственная чистка шумодава (слой «Denoise & Motion»).
    DenoiseSpatial,
}

impl SummaryStage {
    /// Имя стадии в журнале (то же, что в записи `shader_summary`).
    pub(in crate::vulkan_backend::camera) const fn label(self) -> &'static str {
        match self {
            Self::VideoTail => "video_tail",
            Self::VideoWarp => "video_warp",
            Self::FrontLevels => "front_levels",
            Self::AeTiles => "ae_tiles",
            Self::DenoiseHot => "denoise_hot",
            Self::DenoiseTemporal => "denoise_temporal",
            Self::DenoiseReadout => "denoise_readout",
            Self::DenoiseSpatial => "denoise_spatial",
        }
    }

    /// Четыре стадии шумодава: один запрос сводки шумодава отказывает им всем разом.
    pub(in crate::vulkan_backend::camera) const DENOISE_STAGES: [Self; 4] = [
        Self::DenoiseHot,
        Self::DenoiseTemporal,
        Self::DenoiseReadout,
        Self::DenoiseSpatial,
    ];

    /// Стадия журнала для стадии шумодава `stage` (словарь шумодава журналу неизвестен: перевод только здесь).
    pub(in crate::vulkan_backend::camera) const fn of_denoise(stage: denoise_vulkan::DenoiseSummaryStage) -> Self {
        match stage {
            denoise_vulkan::DenoiseSummaryStage::Hot => Self::DenoiseHot,
            denoise_vulkan::DenoiseSummaryStage::Temporal => Self::DenoiseTemporal,
            denoise_vulkan::DenoiseSummaryStage::Readout => Self::DenoiseReadout,
            denoise_vulkan::DenoiseSummaryStage::Spatial => Self::DenoiseSpatial,
        }
    }
}

/// Почему сводки нет, хотя слой включён. Словарь причин события `shader_summary_unavailable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum SummaryFailure {
    /// Конфигурация сводки не имеет (например, точный цветовой хвост без двойной LUT).
    UnsupportedConfig,
    /// Двойники шейдеров или буферы сводки собрать не удалось.
    BuildFailed,
    /// Собранную после fence сводку прочитать не удалось.
    ReadFailed,
    /// Выбранная сетка зон слишком крупна для кадра стадии (сумма поля зоны не поместилась бы в 32 бита): шаг идёт
    /// без сводки, а не проваливается.
    GridTooCoarse,
}

impl SummaryFailure {
    /// Метка причины в журнале (`snake_case`; словарь журналу неизвестен, он только пишет).
    pub(in crate::vulkan_backend::camera) const fn label(self) -> &'static str {
        match self {
            Self::UnsupportedConfig => "unsupported_config",
            Self::BuildFailed => "build_failed",
            Self::ReadFailed => "read_failed",
            Self::GridTooCoarse => "grid_too_coarse",
        }
    }
}
