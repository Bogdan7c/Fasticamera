//! Ошибки сводок шумодава: отдельные причины, которые вызывающему важно различать (не построено / сетка слишком крупна /
//! механизм сводки), и перевод в [`QualityError`] границы шумодава.

use gpu_vulkan::shader_summary::SummaryError;
use isp_vulkan::quality::QualityError;

use super::fields::DenoiseSummaryStage;

/// Ошибка сводок шумодава.
#[derive(Debug, thiserror::Error)]
pub enum DenoiseSummaryError {
    /// Близнецы со сводкой не построены (или построены не для текущей выборки истории): сначала
    /// `FusedDenoiser::ensure_denoise_summaries`.
    #[error("сводки шумодава не построены: {hint}")]
    NotBuilt {
        /// Что сделать.
        hint: &'static str,
    },
    /// У шумодава нет того, на чём строятся близнецы (прямой RAW-путь с ячейковым выходом).
    #[error("сводки шумодава не поддерживаются этой конфигурацией: {reason}")]
    UnsupportedConfig {
        /// Что именно не поддерживается.
        reason: &'static str,
    },
    /// Сумма поля в самой большой зоне могла бы переполнить 32 бита шейдера.
    #[error(
        "сетка сводки {columns}×{rows} слишком крупна для стадии {stage:?} при выходе {width}×{height} ячеек: зона до \
         {zone_cells} ячеек, сумма не поместится в 32 бита"
    )]
    GridTooCoarse {
        /// Какая стадия отвергла сетку.
        stage: DenoiseSummaryStage,
        /// Колонок эффективной сетки.
        columns: u32,
        /// Строк эффективной сетки.
        rows: u32,
        /// Ширина выхода, ячейки.
        width: u32,
        /// Высота выхода, ячейки.
        height: u32,
        /// Ячеек в самой большой зоне.
        zone_cells: u64,
    },
    /// Записей привязок близнеца больше, чем помещается в массив на стеке (ошибка сборки прохода, не данных).
    #[error("близнец стадии {stage:?}: {writes} записей привязок, а в массиве на стеке помещается {capacity}")]
    TooManyBindings {
        /// Стадия, чей проход собрал слишком много записей.
        stage: DenoiseSummaryStage,
        /// Сколько записей (с буфером сводки) потребовалось.
        writes: usize,
        /// Сколько помещается.
        capacity: usize,
    },
    /// Ошибка механизма сводки (неверная сетка или форма, слот вне кольца, Vulkan).
    #[error(transparent)]
    Summary(#[from] SummaryError),
}

impl From<DenoiseSummaryError> for QualityError {
    /// Vulkan остаётся Vulkan, конфигурация — `InvalidConfig`, остальное — неверный вход.
    fn from(error: DenoiseSummaryError) -> Self {
        match error {
            DenoiseSummaryError::Summary(SummaryError::Gpu(gpu)) => Self::Gpu(gpu),
            other @ (DenoiseSummaryError::NotBuilt { .. }
            | DenoiseSummaryError::UnsupportedConfig { .. }
            | DenoiseSummaryError::TooManyBindings { .. }) => Self::InvalidConfig {
                what: format!("сводки шумодава: {other}"),
            },
            other => Self::InvalidInput {
                what: format!("сводки шумодава: {other}"),
            },
        }
    }
}
