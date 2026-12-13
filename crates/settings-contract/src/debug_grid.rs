//! Сетка зон сводки шейдера в настройках (план `flight-recorder`, решения FR21 и FR34).

use serde::{Deserialize, Serialize};

/// Наименьшая сторона сетки: одна зона на весь кадр.
pub const MIN_SUMMARY_GRID_SIDE: u8 = 1;
/// Наибольшая сторона сетки словаря настроек. Рабочий предел задаёт конфиг журнала
/// (`JournalConfig::summary_grid_max_side`); при сборке приложения конфиг проверяет, что выбор страницы в него влезает.
pub const MAX_SUMMARY_GRID_SIDE: u8 = 32;
/// Умолчание: сетка 4×4 (FR21, FR34 — самая лёгкая из четырёх: 4, 8, 16, 32).
pub const DEFAULT_SUMMARY_GRID_SIDE: u8 = 4;

/// Сторона квадратной сетки зон сводки: значение `n` значит сетку n×n. Одна сетка на все слои.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct SummaryGridSetting(u8);

/// Сторона сетки вне допустимого диапазона.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("сторона сетки {value} вне допустимого диапазона {MIN_SUMMARY_GRID_SIDE}..={MAX_SUMMARY_GRID_SIDE}")]
pub struct SummaryGridSettingError {
    /// Что пришло.
    pub value: u8,
}

impl SummaryGridSetting {
    /// Умолчание (см. [`DEFAULT_SUMMARY_GRID_SIDE`]).
    pub const DEFAULT: Self = Self(DEFAULT_SUMMARY_GRID_SIDE);

    /// Сторона сетки: число колонок равно числу строк.
    pub const fn side(self) -> u8 {
        self.0
    }
}

impl Default for SummaryGridSetting {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for SummaryGridSetting {
    type Error = SummaryGridSettingError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if (MIN_SUMMARY_GRID_SIDE..=MAX_SUMMARY_GRID_SIDE).contains(&value) {
            Ok(Self(value))
        } else {
            Err(SummaryGridSettingError { value })
        }
    }
}

impl From<SummaryGridSetting> for u8 {
    fn from(grid: SummaryGridSetting) -> Self {
        grid.0
    }
}
