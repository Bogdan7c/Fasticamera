//! Тумблер «Reference Frames» в настройках (план `flight-recorder`, `sim-11`, решение FR124).
//!
//! Пока включён, RAW-сцена вместе с кадрами сенсора сохраняет раз в секунду готовый кадр видео без сжатия
//! («эталон телефона»): сверка сравнивает с ним картинку порта точка в точку. Без сцены тумблер ничего не делает.

use serde::{Deserialize, Serialize};

/// Снимать ли в RAW-сцене кадры-эталоны.
///
/// `[ПРИМЕНЯЕТСЯ: со следующей сцены]` — приложение читает его на старте сцены; для снимка настроек это
/// `ApplyMoment::Immediately`. В файле — `"off"` или `"on"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceFramesSwitch {
    /// Эталоны не снимаются: ни памяти, ни копий — умолчание.
    #[default]
    Off,
    /// Сцена сохраняет эталоны.
    On,
}

impl ReferenceFramesSwitch {
    /// Снимаются ли эталоны (намерение вместо сравнения с вариантом на месте вызова).
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}
