//! Настройки гиро-стабилизации и поведения горизонта (`VD9`, `VD10`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Режим видеостабилизации (`VD10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizationMode {
    /// Стабилизация отключена (полное поле кадра).
    Off,
    /// Обычная плавная стабилизация с минимальным кропом — умолчание.
    #[default]
    Standard,
    /// Усиленная стабилизация для активного движения/бега (больший запас кропа и сглаживание).
    Action,
    /// Удержание горизонта: в `4K` это `Leveling` (±30–45°), в `1080p/720p` — полный `360° Lock`.
    Horizon,
}

impl StabilizationMode {
    /// Все режимы стабилизации в порядке показа в UI.
    pub const ALL: [Self; 4] = [Self::Off, Self::Standard, Self::Action, Self::Horizon];
}

/// Вычисленное поведение горизонта для конкретного разрешения и режима стабилизации (`VD10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizonBehavior {
    /// Горизонт не удерживается.
    #[default]
    Disabled,
    /// Выравнивание наклона в пределах доступного запаса сенсора (`4K`, ±30–45°).
    Leveling,
    /// Полная блокировка горизонта на 360° (`1080p` и `720p`).
    Full360Lock,
}

/// Ошибка создания [`StabilizationSensitivity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("чувствительность стабилизации должна быть в диапазоне 0..=100, получено {value}")]
pub struct StabilizationSensitivityError {
    /// Отклонённое значение.
    pub value: u8,
}

/// Чувствительность / сила сглаживания стабилизатора (`0..=100`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct StabilizationSensitivity(u8);

impl StabilizationSensitivity {
    /// Значение по умолчанию (`50`).
    pub const DEFAULT: Self = Self(50);

    /// Возвращает число `0..=100`.
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl Default for StabilizationSensitivity {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for StabilizationSensitivity {
    type Error = StabilizationSensitivityError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value <= 100 {
            Ok(Self(value))
        } else {
            Err(StabilizationSensitivityError { value })
        }
    }
}

impl From<StabilizationSensitivity> for u8 {
    fn from(value: StabilizationSensitivity) -> Self {
        value.0
    }
}

/// Кривая реакции стабилизатора на быструю панораму (решение `A1` сессии `06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanResponseCurve {
    /// Мягкое отпускание при намеренно быстром развороте (> ~30°/с) без «резинового» отката — умолчание.
    #[default]
    AdaptiveRelease,
    /// Максимально жёсткое удержание («штатив») даже при быстром повороте.
    LockedHold,
}

impl PanResponseCurve {
    /// Все варианты кривой реакции в порядке показа в настройках.
    pub const ALL: [Self; 2] = [Self::AdaptiveRelease, Self::LockedHold];
}

/// Полный набор настроек стабилизации видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StabilizationSettings {
    /// Режим стабилизации (`Off / Standard / Action / Horizon`).
    pub mode: StabilizationMode,
    /// Чувствительность / сила сглаживания (`0..=100`).
    pub sensitivity: StabilizationSensitivity,
    /// Реакция стабилизатора на быструю панораму (`AdaptiveRelease / LockedHold`).
    pub pan_response: PanResponseCurve,
}
