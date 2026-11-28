//! Настройка «Пресет при запуске» (решение 349): какой вид стартует камера.
//!
//! Запуск ДО рендера: начальный вид обязан быть выбран к сборке бэкенда, чтобы действовать с первого кадра.
//!
//! * `LastUsed` (умолчание) — ничего не делаем: библиотека уже помнит активный пресет и правки поверх него.
//! * `Builtin` / `User` — выбираем этот пресет; несохранённые правки поверх прошлого пресета при этом
//!   сбрасываются (`LookIntent::SelectPreset` делает активным выбранный и обнуляет правки).
//! * Удалённый или испорченный пользовательский пресет — не отказ запуска: стартует встроенный по умолчанию
//!   (`look_presets.startup_preset`), а проблема уходит плашкой тем же каналом, что проблемы файла пресетов
//!   (`LookProblemKind::Rejected(NotFound)` → «PRESET MISSING»).

use look_contract::{BuiltinPreset, LookIntent, LookProblemKind, PresetError, PresetId, UserPresetId};
use look_presets::PresetStoreConfig;
use settings_contract::{BuiltinLook, StartupPreset};

use crate::look_service::LookHandle;

const LOG_TARGET: &str = "fasticamera::settings";

/// Чем закончился выбор стартового пресета.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupPresetOutcome {
    /// Настройка «последний использованный»: вид не тронут.
    LeftAsLastUsed,
    /// Выбранный пресет стал активным, правки сброшены.
    Selected(PresetId),
    /// Выбранного пользовательского пресета нет: активен встроенный по умолчанию, проблема поднята плашкой.
    FellBackToBuiltinDefault {
        /// Какой пресет искали.
        missing: PresetId,
    },
    /// Библиотека отвергла и запасной выбор (недостижимо для встроенных): вид остался как был, причина в журнале.
    SelectionFailed,
}

/// Словарь настроек → пресет библиотеки.
fn preset_of(startup: StartupPreset) -> Option<PresetId> {
    match startup {
        StartupPreset::LastUsed => None,
        StartupPreset::Builtin(BuiltinLook::Honest) => Some(PresetId::Builtin(BuiltinPreset::Honest)),
        StartupPreset::Builtin(BuiltinLook::AsEye) => Some(PresetId::Builtin(BuiltinPreset::AsEye)),
        StartupPreset::User(key) => Some(PresetId::User(UserPresetId(key.0))),
    }
}

/// Применяет настройку при запуске. Диск не ждёт: запись библиотеки уходит в её поток.
pub fn apply_startup_preset(
    look: &LookHandle,
    startup: StartupPreset,
    presets: &PresetStoreConfig,
) -> StartupPresetOutcome {
    let Some(wanted) = preset_of(startup) else {
        return StartupPresetOutcome::LeftAsLastUsed;
    };
    match look.apply(LookIntent::SelectPreset(wanted)) {
        Ok(_) => {
            tracing::info!(target: LOG_TARGET, ?wanted, "пресет при запуске выбран, правки сброшены");
            StartupPresetOutcome::Selected(wanted)
        }
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, ?wanted, %error, "пресет при запуске не выбран: стартует встроенный по умолчанию");
            fall_back_to_builtin_default(look, wanted, error, presets)
        }
    }
}

/// Запасной путь: встроенный пресет по умолчанию + плашка проблемы.
fn fall_back_to_builtin_default(
    look: &LookHandle,
    missing: PresetId,
    error: PresetError,
    presets: &PresetStoreConfig,
) -> StartupPresetOutcome {
    let fallback = PresetId::Builtin(presets.startup_preset);
    // Плашка поднимается до выбора запасного: проблема файла (карантин) её не вытеснит, а её — не вытеснит.
    look.raise_startup_problem(LookProblemKind::Rejected(error));
    match look.apply(LookIntent::SelectPreset(fallback)) {
        Ok(_) => StartupPresetOutcome::FellBackToBuiltinDefault { missing },
        Err(error) => {
            tracing::error!(target: LOG_TARGET, ?fallback, %error, "и встроенный пресет по умолчанию не выбран: вид не тронут");
            StartupPresetOutcome::SelectionFailed
        }
    }
}

#[cfg(test)]
#[path = "startup_preset_tests.rs"]
mod tests;
