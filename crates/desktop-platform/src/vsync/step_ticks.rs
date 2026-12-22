//! Тики экрана по команде пошагового водителя (`sim-10`, E167).

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use super::Registry;
use crate::clock::MonotonicReader;

/// Рука водителя на такте экрана. Дёшево клонируется.
#[derive(Clone)]
pub struct StepTicks {
    subscriptions: Registry,
    clock: Arc<MonotonicReader>,
    period: Duration,
}

impl StepTicks {
    pub(super) fn new(subscriptions: Registry, clock: Arc<MonotonicReader>, period: Duration) -> Self {
        Self {
            subscriptions,
            clock,
            period,
        }
    }

    /// Сколько времени между тиками: сетку тиков ведёт водитель вместе с кадрами сцены.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// Тик «сейчас» по часам приложения. Возвращает, скольким рендерам он достался (ноль — экран ещё не показан).
    pub fn tick(&self) -> usize {
        let now = self.clock.now();
        let mut subscriptions = self.subscriptions.lock().unwrap_or_else(PoisonError::into_inner);
        let mut listeners = 0;
        subscriptions.retain(|weak| {
            let Some(core) = weak.upgrade() else { return false };
            // Правило полупериода здесь ни при чём: водитель тикает ровно по сетке и двух тиков подряд не даёт.
            listeners += usize::from(core.publish_metronome_tick(now));
            true
        });
        listeners
    }
}
