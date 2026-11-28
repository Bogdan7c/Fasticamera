//! Настройка вида: какой пресет включать при запуске (решение 349).

use serde::{Deserialize, Serialize};

/// Встроенный пресет вида (набор совпадает со встроенными `look-presets`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinLook {
    /// «Честный».
    Honest,
    /// «Как глаз».
    AsEye,
}

/// Устойчивый ключ пользовательского пресета в настройках (число из хранилища пресетов).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UserPresetKey(pub u64);

/// Какой вид включать при запуске. Удалённый или испорченный пользовательский пресет
/// заменяется встроенным с предупреждением, запуск не отказывает (решение 349). `[ПРИМЕНЯЕТСЯ: при следующем запуске]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupPreset {
    /// Последний использованный — умолчание, как работало до 16.
    #[default]
    LastUsed,
    /// Конкретный встроенный.
    Builtin(BuiltinLook),
    /// Конкретный свой.
    User(UserPresetKey),
}

/// Группа «Вид».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LookSettings {
    /// Пресет при запуске.
    pub startup: StartupPreset,
}
