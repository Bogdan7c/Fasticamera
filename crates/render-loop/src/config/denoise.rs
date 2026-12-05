//! Конфигурация продуктового шумодава видоискателя (сессии `09`, `10a`, решения `DN102`–`DN105`, `DN114`).

use serde::{Deserialize, Serialize};

/// Режим шумодава живого видоискателя (переключается на ходу без перезапуска потока).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewfinderDenoiseMode {
    /// Шумодав выключен: работает чистый `ViewfinderFrontPass` без выделения памяти шумодава и пирамид.
    Off,
    /// Полный двусторонний фильтр (`HotPixels + Anchored CR5 + Bilateral 5×5`).
    Bilateral5x5,
    /// Усиленный хроматический режим (`HotPixels + Anchored CR5 + ChromaOnlyHalfRes 5×5`).
    ChromaOnlyHalfRes,
    /// Облегчённый двусторонний фильтр (`HotPixels + Anchored CR5 + Bilateral 3×3`).
    Bilateral3x3,
    /// Продуктовый режим по умолчанию (`DN114`): `HotPixels + Anchored CR5 + ChromaOnlyHalfRes 3×3`.
    #[default]
    ChromaOnlyHalfRes3x3,
}

impl ViewfinderDenoiseMode {
    /// Включён ли шумодав.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Политика оценки движения между кадрами видоискателя (`DN104`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewfinderDenoiseAlignment {
    /// Гироскоп как подсказка + уточнение по пирамиде яркости на GPU (`LiveAlignmentSession`, 2 МБ).
    #[default]
    GyroAndImage,
    /// Только гироскоп (`camera-motion::gyro`): 0 МБ пирамид и 0 мс совмещения на GPU.
    GyroOnly,
}

/// Стартовая конфигурация шумодава видоискателя в секции `viewfinder.denoise`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ViewfinderDenoiseConfig {
    /// Режим шумодава при старте.
    pub mode: ViewfinderDenoiseMode,
    /// Режим выравнивания при старте.
    pub alignment: ViewfinderDenoiseAlignment,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_dn114_and_dn104() {
        let cfg = ViewfinderDenoiseConfig::default();
        assert_eq!(cfg.mode, ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3);
        assert_eq!(cfg.alignment, ViewfinderDenoiseAlignment::GyroAndImage);
        assert!(cfg.mode.is_enabled());
        assert!(!ViewfinderDenoiseMode::Off.is_enabled());
    }
}
