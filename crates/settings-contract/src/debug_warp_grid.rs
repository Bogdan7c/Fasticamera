//! Подробность сетки искажения стабилизатора в настройках (план `flight-recorder`, решение FR30).
//!
//! Слой журнала «Stabilization & Gyro» по умолчанию пишет только сводку сетки (наибольший сдвиг узла в записи
//! кадра). Полная сетка каждого кадра — это порядка +18 МБ журнала в минуту в 1080p60, поэтому она включается
//! отдельным тумблером и без слоя ничего не делает (журнал сам игнорирует её без слоя, E13).

use serde::{Deserialize, Serialize};

/// Сколько данных о сетке искажения пишет слой стабилизации.
///
/// В файле настроек — `"summary_only"` или `"full"` (как `LayerSwitch` у соседей: имя варианта в `snake_case`).
/// Значение фиксируется журналом на старте записи (E14); для настроек это `ApplyMoment::Immediately`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarpGridSetting {
    /// Только сводка сетки в записи кадра — умолчание.
    #[default]
    SummaryOnly,
    /// Ещё и полная сетка каждого кадра (то, что ушло в шейдер).
    Full,
}

impl WarpGridSetting {
    /// Включена ли полная сетка (намерение вместо сравнения с вариантом на месте вызова).
    pub const fn is_full(self) -> bool {
        matches!(self, Self::Full)
    }
}
