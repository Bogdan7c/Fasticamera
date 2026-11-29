//! Передача входа рекордера сценарию adb. Сценарии создаются без аргументов (`CameraScenario::observing`), поэтому
//! вход кладёт composition root в процессный реестр, а сценарий читает его на старте. Реестр — единственное
//! глобальное состояние записи серий; тесты сценария строят его через [`super::scenario::RawSeriesScenario::with_access`]
//! и реестра не касаются.

use std::sync::OnceLock;

use super::session::RecAccess;

static ACCESS: OnceLock<RecAccess> = OnceLock::new();

/// Регистрирует вход рекордера. `false` — уже зарегистрирован (повторная сборка в процессе: первая остаётся).
pub fn install(access: RecAccess) -> bool {
    ACCESS.set(access).is_ok()
}

/// Вход рекордера; `None` — запись серий в этом процессе не поднялась.
pub fn installed() -> Option<RecAccess> {
    ACCESS.get().cloned()
}
