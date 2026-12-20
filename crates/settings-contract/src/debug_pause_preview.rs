//! Тумблер «Pause Preview» в настройках (план `flight-recorder`, `sim-04b`, решение FR106).
//!
//! Пока раздача RAW-сцен по Wi-Fi включена, камера без дела греет телефон (защита от перегрева выключила Wi-Fi и
//! оборвала забор сцен). Тумблер говорит приложению, ставить ли камеру на тёплую паузу на время раздачи. Сам он
//! ничего не останавливает: решение «пора на паузу» принимает экран по ВСЕМ причинам сразу (раздача, занятость
//! камеры, страница настроек), а исполняет приложение.

use serde::{Deserialize, Serialize};

/// Умолчание тумблера «Pause Preview»: ОДНА точка, где меняется умолчание. Включено: по решению владельца
/// раздача важнее живого видоискателя.
pub const PAUSE_PREVIEW_DEFAULT: PausePreviewSwitch = PausePreviewSwitch::On;

/// Ставить ли камеру на паузу, пока раздаются сцены.
///
/// `[ПРИМЕНЯЕТСЯ: сразу]` (`ApplyMoment::Immediately`): паузу экран пересчитывает каждый кадр. В файле — `"off"`
/// или `"on"` (имя варианта в `snake_case`, как у `RawSceneSwitch`). Файл без поля читается с умолчанием
/// [`PAUSE_PREVIEW_DEFAULT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PausePreviewSwitch {
    /// Камера остаётся живой и во время раздачи.
    Off,
    /// Пока сцены раздаются, камера на паузе.
    On,
}

impl Default for PausePreviewSwitch {
    fn default() -> Self {
        PAUSE_PREVIEW_DEFAULT
    }
}

impl PausePreviewSwitch {
    /// Включена ли пауза (намерение вместо сравнения с вариантом на месте вызова).
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}
