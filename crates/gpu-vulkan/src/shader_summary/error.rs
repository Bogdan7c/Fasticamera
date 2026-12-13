//! Ошибки сводки шейдера: неверная сетка, имена, форма dispatch и слот — отдельно от ошибок Vulkan.

use crate::error::GpuError;

/// Ошибка механизма сводки. Причины различимы: вызывающий отличает «неверные входные данные» от «слота нет» и от
/// «Vulkan отказал».
#[derive(Debug, thiserror::Error)]
pub enum SummaryError {
    /// Сетка зон вне `1..=32` по оси.
    #[error("сетка сводки {columns}×{rows} вне 1..={max}×1..={max}")]
    InvalidGrid {
        /// Запрошено колонок.
        columns: u32,
        /// Запрошено строк.
        rows: u32,
        /// Предел по оси.
        max: u32,
    },
    /// Имена полей нарушают правила (число, пустое имя, не snake_case, повтор).
    #[error("имена полей сводки: {reason}")]
    InvalidFields {
        /// Что именно не так.
        reason: String,
    },
    /// Форма dispatch не сходится (нулевой размер, группы не покрывают выход).
    #[error("форма dispatch сводки: {reason}")]
    InvalidShape {
        /// Что именно не так.
        reason: String,
    },
    /// Номер слота кадра вне кольца.
    #[error("слот сводки {slot} вне 0..{slots}")]
    SlotOutOfRange {
        /// Запрошенный слот.
        slot: usize,
        /// Сколько слотов в кольце.
        slots: usize,
    },
    /// Ошибка Vulkan или ресурса GPU.
    #[error(transparent)]
    Gpu(#[from] GpuError),
}
