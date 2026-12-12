//! Что журнал узнаёт о «среде» в момент нажатия «Запись» для заголовка: нагрев, питание и режим подсказки системе.
//!
//! [`StartEnvironmentSource`] — не владелец данных, а набор ссылок на владельцев: нагрев читается у `ThermalPolicy`,
//! питание — у выборки батареи ([`super::environment::EnvironmentSampler`]), режим подсказки задан конфигом рендера
//! на всю сборку. Копий состояния здесь нет; все части подключаются позже журнала (оболочка и политика создаются
//! после `initialize`), поэтому до подключения поле просто не пишется в заголовок.

use std::sync::{Arc, OnceLock};

use frame_journal::PerformanceHintMode;

use super::environment::EnvironmentSampler;
use super::recording_header::StartEnvironment;
use super::thermal_source::ThermalSource;

/// Источники полей среды для заголовка записи. Дёшево клонируется; клоны делят подключения.
#[derive(Clone, Default)]
pub struct StartEnvironmentSource {
    pub(super) thermal: ThermalSource,
    pub(super) power: EnvironmentSampler,
    /// Режим подсказки системе на эту сборку: подключается один раз при сборке приложения.
    pub(super) performance_hint: Arc<OnceLock<PerformanceHintMode>>,
}

impl StartEnvironmentSource {
    /// Источники среды одного журнала: выборка питания приходит от ссылки на журнал (её клоны делят поток чтения).
    pub fn new(power: EnvironmentSampler) -> Self {
        Self {
            thermal: ThermalSource::default(),
            power,
            performance_hint: Arc::default(),
        }
    }

    /// Фиксирует режим подсказки системе. `false` — режим уже зафиксирован, новый не принят.
    pub fn attach_performance_hint(&self, mode: PerformanceHintMode) -> bool {
        self.performance_hint.set(mode).is_ok()
    }

    /// Снимок среды СЕЙЧАС. Ничего не ждёт: питание берётся из кэша выборки (нет кэша — поля нет).
    pub fn capture(&self) -> StartEnvironment {
        StartEnvironment {
            thermal_at_start: self.thermal.level_now(),
            power_at_start: self.power.power_at_start(),
            performance_hint: self.performance_hint.get().copied(),
        }
    }
}
