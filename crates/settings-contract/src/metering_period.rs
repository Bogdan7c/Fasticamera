//! Частота замера автоматики экспозиции (план `flight-recorder`, FR39).
//!
//! Это НЕ настройка журнала, а фактическая скорость замера: автоматика меряет яркость сцены на каждом N-м
//! обработанном кадре видоискателя. Меньше N — чаще замер, быстрее реакция на смену света и выше нагрузка на видеокарту
//! (стадия статистики стоила ≈ 55 мА из ≈ 119 мА всего ISP, замер 07a); больше N — реже замер и ступенчатее подстройка.
//! Диапазон 1…15 выбрал владелец: «от 1 кадра до 15».

use serde::{Deserialize, Serialize};

/// Наименьший период: замер на каждом кадре.
pub const MIN_METERING_PERIOD: u8 = 1;
/// Наибольший период: замер на каждом 15-м кадре (при 60 к/с — 4 замера в секунду).
pub const MAX_METERING_PERIOD: u8 = 15;
/// Умолчание: каждый 4-й кадр (15 замеров в секунду при 60 к/с) — поведение до появления настройки. Значение
/// продублировано в конфиге рендера (`viewfinder.auto_exposure.statistics_every_n_frames`); совпадение держит тест
/// в приложении.
pub const DEFAULT_METERING_PERIOD: u8 = 4;

/// Период замера автоматики: «каждый N-й кадр», N в [`MIN_METERING_PERIOD`]`..=`[`MAX_METERING_PERIOD`].
///
/// Непроверенного значения не существует: экран, файл настроек и параметр запуска проходят одну и ту же проверку
/// ([`TryFrom<u8>`]). `[ПРИМЕНЯЕТСЯ: сразу]` — на работающем видоискателе, без перезапуска.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct MeteringPeriod(u8);

/// Период вне допустимого диапазона.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("период замера {value} вне допустимого диапазона {MIN_METERING_PERIOD}..={MAX_METERING_PERIOD}")]
pub struct MeteringPeriodError {
    /// Что пришло.
    pub value: u8,
}

impl MeteringPeriod {
    /// Умолчание (см. [`DEFAULT_METERING_PERIOD`]).
    pub const DEFAULT: Self = Self(DEFAULT_METERING_PERIOD);
    /// Замер на каждом кадре.
    pub const EVERY_FRAME: Self = Self(MIN_METERING_PERIOD);

    /// Замер на каждом N-м кадре: N от 1 (каждый кадр) до 15.
    pub const fn every_n_frames(self) -> u8 {
        self.0
    }

    /// Замер на каждом кадре (N = 1): экрану это подпись «Every frame», а не «Every 1 frames».
    pub const fn is_every_frame(self) -> bool {
        self.0 == MIN_METERING_PERIOD
    }
}

impl Default for MeteringPeriod {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for MeteringPeriod {
    type Error = MeteringPeriodError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if (MIN_METERING_PERIOD..=MAX_METERING_PERIOD).contains(&value) {
            Ok(Self(value))
        } else {
            Err(MeteringPeriodError { value })
        }
    }
}

impl From<MeteringPeriod> for u8 {
    fn from(period: MeteringPeriod) -> Self {
        period.0
    }
}
