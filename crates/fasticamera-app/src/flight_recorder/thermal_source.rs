//! Уровень нагрева для заголовка записи (`header.thermal_at_start`): рекордер читает его у владельца.
//!
//! Владелец тепловых показаний — `ThermalPolicy` (его пишет только поток маршрутизатора, V8). Копии состояния здесь
//! нет: источник держит ссылку на политику и в момент старта записи спрашивает у неё последнее показание. Политика
//! создаётся позже журнала (журнал — при `initialize`, политика — в `ensure_installed`), поэтому ссылка
//! подключается ОДИН раз и позже; до подключения (и в сценариях/тестах без политики) уровень неизвестен.
//!
//! Зачем: `thermal_changed` пишется только при смене уровня, и запись целиком на одном уровне иначе не несла бы
//! тепла вообще.

use std::sync::{Arc, OnceLock};

use frame_journal::record::ThermalLevel;
use shell_contract::thermal_policy::ThermalPolicy;

use super::thermal::thermal_level_of;

/// Уровень нагрева «сейчас» по последнему показанию `ThermalPolicy`. Дёшево клонируется; клоны делят подключение.
#[derive(Clone, Default)]
pub struct ThermalSource {
    /// Политика подключается один раз (корень композиции); повторное подключение игнорируется.
    policy: Arc<OnceLock<Arc<ThermalPolicy>>>,
}

impl ThermalSource {
    /// Подключает владельца показаний. `false` — политика уже была подключена, новая не принята.
    pub fn attach(&self, policy: Arc<ThermalPolicy>) -> bool {
        self.policy.set(policy).is_ok()
    }

    /// Уровень по последнему показанию; `None` — политика не подключена или показаний ещё не было
    /// (в заголовке поле тогда не пишется).
    pub fn level_now(&self) -> Option<ThermalLevel> {
        let policy = self.policy.get()?;
        policy.latest_reading().map(|reading| thermal_level_of(reading.status))
    }
}

#[cfg(test)]
#[path = "thermal_source_tests.rs"]
mod tests;
