//! Помощники кадрирования и отклик.

use serde::{Deserialize, Serialize};

/// Включён ли помощник (сетка, уровень). Помнится всегда (решение 348).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Aid {
    /// Выключен — умолчание.
    #[default]
    Off,
    /// Включён.
    On,
}

/// Группа «Помощники кадрирования».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FramingAids {
    /// Сетка.
    pub grid: Aid,
    /// Уровень горизонта.
    pub level: Aid,
}

/// Вибро-отклик.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Haptics {
    /// Включён — умолчание.
    #[default]
    On,
    /// Выключен.
    Off,
}

/// Группа «Отклик».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FeedbackSettings {
    /// Вибро-отклик.
    pub haptics: Haptics,
}
