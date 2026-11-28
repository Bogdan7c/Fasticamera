//! Настройки, которые человек меняет на лету и которые живут вне [`super::commands::Desired`]:
//! тёплая пауза потока (решение 350) и защита от мерцания ламп (решения 67, 77).
//!
//! Обе — выбор экрана, а не желаемое состояние камеры: `Close` и смена камеры их не сбрасывают.
//! Команды решаются чисто (меняют только своё поле), а эффект на железо — `reconcile`, который
//! читает эти поля при построении повторяющегося запроса.

use std::time::Instant;

use camera_contract::three_a::FlickerProtectionSetting;

use super::CameraEngine;
use crate::command::CommandOutcome;
use crate::streaming_pause::StreamingPause;
use crate::three_a_control::PlanRefresh;

impl CameraEngine {
    /// Команда `SetStreamingPause`: запомнить паузу. Работает без потока, без камеры и в фоне.
    pub(super) fn decide_set_streaming_pause(&mut self, pause: StreamingPause) -> CommandOutcome {
        if self.streaming_pause == pause {
            return CommandOutcome::AlreadyInState;
        }
        self.streaming_pause = pause;
        CommandOutcome::Accepted
    }

    /// Эффект принятой паузы: довести запрос до нового значения и согласовать тёплых соседей.
    pub(super) fn apply_streaming_pause(&mut self, now: Instant) {
        match self.streaming_pause {
            StreamingPause::Paused => {
                // Поток встанет, а соседям рядом с неработающей основной делать нечего: закрыть и завершить
                // спрос (как при закрытии камеры). Закрываем здесь явно: `reconcile` может быть заперт.
                self.close_standby_resources();
                self.standby.end_demand();
            }
            StreamingPause::Running => {
                // Спрос закончился на паузе; экран шлёт новое намерение только при жесте, поэтому возвращаем
                // тот спрос, который был в последнем прочитанном намерении (`NotNeeded` оставляет «нет спроса»).
                if let Some(demand) = self.lens.last_standby_demand() {
                    let delay = self.config.standby.release_delay();
                    self.standby.set_demand(demand, now, delay);
                }
            }
        }
        self.reconcile(now);
    }

    /// Команда `SetFlickerProtection`: запомнить выбор. Желаемое состояние камеры не меняется.
    pub(super) fn decide_set_flicker_protection(&mut self, setting: FlickerProtectionSetting) -> CommandOutcome {
        if self.flicker == setting {
            return CommandOutcome::AlreadyInState;
        }
        self.flicker = setting;
        CommandOutcome::Accepted
    }

    /// Эффект принятой защиты: сообщить нашему AE и перестроить запрос.
    ///
    /// Вендорский AE защиту не хранит: её несёт режим ANTIBANDING, который бэкенд получает от движка перед
    /// каждым запросом (`start_repeating`), а запрос уходит заново, потому что `flicker` входит в
    /// `RepeatingRequest`. Для нашего AE `PlanRefresh::Changed` значит другую кратность выдержки в плане;
    /// дальше всё делает тот же `reconcile`, поэтому результат исполнителя отдельно не разбираем.
    pub(super) fn apply_flicker_protection(&mut self, now: Instant) {
        let _refresh: PlanRefresh = self.three_a.set_flicker_protection(self.flicker);
        self.reconcile(now);
    }
}
