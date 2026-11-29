//! Группа «Рекордер»: настройки записи серий RAW (сборка REC, решение DN18).
//! Значения живут в словаре и файле во всех сборках; строка на экране видна только в сборке-рекордере.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Длина серии записи RAW. `[ПРИМЕНЯЕТСЯ: со следующего снимка]` (идущая серия не меняется).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesLength {
    /// 1 секунда.
    OneSecond,
    /// 3 секунды — умолчание (DN18).
    #[default]
    ThreeSeconds,
    /// 5 секунд.
    FiveSeconds,
}

impl SeriesLength {
    /// Все значения от короткого к длинному (порядок показа на подстранице).
    pub const ALL: [Self; 3] = [Self::OneSecond, Self::ThreeSeconds, Self::FiveSeconds];

    /// Длительность серии: единственное место, где вариант превращается в секунды.
    pub const fn duration(self) -> Duration {
        match self {
            Self::OneSecond => Duration::from_secs(1),
            Self::ThreeSeconds => Duration::from_secs(3),
            Self::FiveSeconds => Duration::from_secs(5),
        }
    }
}

/// Группа «Рекордер».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RecorderSettings {
    /// Длина серии.
    pub series_length: SeriesLength,
}
