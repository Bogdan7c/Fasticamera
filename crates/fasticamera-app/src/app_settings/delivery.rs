//! «Желаемое против принятого» для настроек, которые надо донести до получателя: движка, рендера.
//!
//! Тот же принцип, что у паузы слежения за белым (`camera_white_hold`): одноразовое «поставь» ломается на любой
//! потере (полная очередь движка, поток рендера не принял), поэтому получатель сверяется с желанием каждый кадр
//! и получает недостающее, пока не примет. У КАЖДОГО получателя своя запись «что он принял»: один отказ
//! (например, полная очередь движка) не мешает остальным получателям и не теряет своё значение.
//!
//! * «Принято» — получатель принял команду (`Accepted`). Команды уровня идемпотентны (`AlreadyInState` — тоже
//!   успех), ждать ответа «выполнено» не нужно.
//! * Любой отказ оставляет разницу непринятой: повтор на следующем кадре, счётчик по виду отказа, а в журнал —
//!   одна строка на серию отказов (не на каждый кадр).
//! * Начальное принятое — «неизвестно»: экран мог смениться при живом движке, и первый кадр обязан сообщить
//!   получателю желание (повтор безвреден).

use std::fmt::Debug;

const LOG_TARGET: &str = "fasticamera::settings";

/// Как получатель ответил на доставку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Принято получателем.
    Accepted,
    /// Очередь получателя полна: повтор на следующем кадре.
    QueueFull,
    /// Получателя нет или он остановлен (движок не поднялся, поток рендера завершён): повтор не вредит, но и не
    /// поможет, пока получатель не вернётся.
    Unavailable,
}

/// Счётчики доставки одному получателю.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeliveryCounters {
    /// Принятые доставки (включая самую первую и повторы после отказов).
    pub accepted: u64,
    /// Отказы полной очереди.
    pub queue_full: u64,
    /// Отказы «получателя нет».
    pub unavailable: u64,
}

/// Желаемое и принятое значение для одного получателя.
#[derive(Debug)]
pub(crate) struct AcknowledgedLevel<Value> {
    /// Что доставляем (для журнала).
    label: &'static str,
    /// Что получатель уже принял; `None` — ничего не сообщали.
    acknowledged: Option<Value>,
    /// Серия отказов уже записана в журнал.
    failure_logged: bool,
    counters: DeliveryCounters,
}

impl<Value: Copy + PartialEq + Debug> AcknowledgedLevel<Value> {
    pub(crate) fn new(label: &'static str) -> Self {
        Self {
            label,
            acknowledged: None,
            failure_logged: false,
            counters: DeliveryCounters::default(),
        }
    }

    /// Что получатель принял последним.
    pub(crate) fn acknowledged(&self) -> Option<Value> {
        self.acknowledged
    }

    pub(crate) fn counters(&self) -> DeliveryCounters {
        self.counters
    }

    /// Каждый кадр: приводит принятое к желаемому. Совпало — ничего не шлёт и почти ничего не стоит.
    pub(crate) fn drive(&mut self, desired: Value, deliver: impl FnOnce(Value) -> Delivery) {
        if self.acknowledged == Some(desired) {
            return;
        }
        match deliver(desired) {
            Delivery::Accepted => {
                self.counters.accepted += 1;
                self.acknowledged = Some(desired);
                self.failure_logged = false;
            }
            Delivery::QueueFull => {
                self.counters.queue_full += 1;
                self.note_failure(desired, "очередь получателя полна");
            }
            Delivery::Unavailable => {
                self.counters.unavailable += 1;
                self.note_failure(desired, "получателя нет");
            }
        }
    }

    fn note_failure(&mut self, desired: Value, reason: &'static str) {
        if !self.failure_logged {
            self.failure_logged = true;
            tracing::warn!(
                target: LOG_TARGET,
                what = self.label,
                ?desired,
                reason,
                "настройка не принята получателем: повтор на следующем кадре"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejected_value_is_retried_until_accepted_and_then_never_resent() {
        let mut level = AcknowledgedLevel::<u32>::new("тест");
        let mut sent = Vec::new();
        level.drive(7, |value| {
            sent.push(value);
            Delivery::QueueFull
        });
        assert_eq!(level.acknowledged(), None, "отказ не считается принятым");
        level.drive(7, |value| {
            sent.push(value);
            Delivery::Unavailable
        });
        level.drive(7, |value| {
            sent.push(value);
            Delivery::Accepted
        });
        level.drive(7, |value| {
            sent.push(value);
            Delivery::Accepted
        });
        assert_eq!(sent, vec![7, 7, 7], "после принятия повторов нет");
        assert_eq!(level.acknowledged(), Some(7));
        assert_eq!(
            level.counters(),
            DeliveryCounters {
                accepted: 1,
                queue_full: 1,
                unavailable: 1
            }
        );
    }

    #[test]
    fn a_new_desire_replaces_the_accepted_one_and_the_old_value_is_not_resurrected() {
        let mut level = AcknowledgedLevel::<u32>::new("тест");
        level.drive(1, |_| Delivery::Accepted);
        level.drive(2, |_| Delivery::QueueFull);
        assert_eq!(
            level.acknowledged(),
            Some(1),
            "принятое — прежнее, пока новое не принято"
        );
        let mut sent = Vec::new();
        level.drive(2, |value| {
            sent.push(value);
            Delivery::Accepted
        });
        assert_eq!((sent, level.acknowledged()), (vec![2], Some(2)));
    }
}
