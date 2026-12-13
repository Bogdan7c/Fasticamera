//! Размер сетки зон сводки: сторона квадрата из настройки владельца и итоговая сетка «колонки × строки».

use serde::Serialize;

use crate::config::{DEFAULT_SUMMARY_GRID_SIDE, MAX_SUMMARY_GRID_SIDE};

/// Сторона сетки зон выбрана вне допустимых пределов `1..=MAX_SUMMARY_GRID_SIDE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("summary grid side {side} is outside 1..={MAX_SUMMARY_GRID_SIDE}")]
pub struct SummaryGridError {
    /// Присланная сторона.
    pub side: u32,
}

/// Одна сторона сетки зон (число колонок или строк): гарантированно `1..=MAX_SUMMARY_GRID_SIDE`.
///
/// Тип-обёртка нужна, чтобы нигде дальше (буфер видеокарты, запись сводки) не проверять границу заново.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct SummaryGridSide(u32);

impl SummaryGridSide {
    /// Сторона по умолчанию (FR21: 4).
    pub const DEFAULT: Self = Self(DEFAULT_SUMMARY_GRID_SIDE);
    /// Наибольшая сторона, которую вообще можно выразить (жёсткий предел массивов).
    pub const MAX: Self = Self(MAX_SUMMARY_GRID_SIDE);

    /// Сторона из числа; вне `1..=MAX_SUMMARY_GRID_SIDE` — ошибка, а не молчаливая подгонка.
    pub const fn new(side: u32) -> Result<Self, SummaryGridError> {
        if side >= 1 && side <= MAX_SUMMARY_GRID_SIDE {
            Ok(Self(side))
        } else {
            Err(SummaryGridError { side })
        }
    }

    /// Число колонок (строк) как обычное число.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Не больше `limit`: сторона, урезанная до предела конфига.
    pub const fn at_most(self, limit: Self) -> Self {
        if self.0 <= limit.0 { self } else { limit }
    }
}

impl Default for SummaryGridSide {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Сетка зон: сколько колонок и строк. Служба применяет квадрат из настройки, но запись сводки несёт
/// «эффективную» сетку, которая может быть не квадратной (видеокарта урезает сетку до числа рабочих групп).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct JournalSummaryGrid {
    columns: SummaryGridSide,
    rows: SummaryGridSide,
}

impl JournalSummaryGrid {
    /// Сетка по умолчанию 4×4.
    pub const DEFAULT: Self = Self::square(SummaryGridSide::DEFAULT);

    /// Квадратная сетка `side × side` (то, что выбирает владелец в настройках).
    pub const fn square(side: SummaryGridSide) -> Self {
        Self {
            columns: side,
            rows: side,
        }
    }

    /// Сетка с разным числом колонок и строк (эффективная сетка записи).
    pub const fn new(columns: SummaryGridSide, rows: SummaryGridSide) -> Self {
        Self { columns, rows }
    }

    /// Число колонок.
    pub const fn columns(self) -> SummaryGridSide {
        self.columns
    }

    /// Число строк.
    pub const fn rows(self) -> SummaryGridSide {
        self.rows
    }

    /// Сколько зон в сетке.
    pub const fn zone_count(self) -> usize {
        (self.columns.get() * self.rows.get()) as usize
    }

    /// Сетка, у которой обе стороны не больше `limit` (предел из конфига службы).
    pub const fn limited_to(self, limit: SummaryGridSide) -> Self {
        Self {
            columns: self.columns.at_most(limit),
            rows: self.rows.at_most(limit),
        }
    }

    /// Упаковка в одно число для атомарной публикации приёмникам: колонки в старшем байте, строки в младшем.
    /// Каждая сторона не больше 32 (`MAX_SUMMARY_GRID_SIDE`), поэтому в байт помещается с запасом.
    pub(crate) const fn pack(self) -> u32 {
        (self.columns.get() << 8) | self.rows.get()
    }

    /// Обратное к [`Self::pack`]. Неверное значение (такого не публикуют) даёт сетку по умолчанию.
    pub(crate) fn unpack(packed: u32) -> Self {
        let columns = SummaryGridSide::new(packed >> 8);
        let rows = SummaryGridSide::new(packed & 0xFF);
        match (columns, rows) {
            (Ok(columns), Ok(rows)) => Self::new(columns, rows),
            _ => Self::DEFAULT,
        }
    }
}

impl Default for JournalSummaryGrid {
    fn default() -> Self {
        Self::DEFAULT
    }
}
