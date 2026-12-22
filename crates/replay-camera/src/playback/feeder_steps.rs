//! Точный шаг на стоящих часах глазами одной камеры.
//!
//! Правило: один шаг — ровно один СЛЕДУЮЩИЙ кадр сцены от каждой играющей камеры, и на паузе тоже. Основная берёт
//! заказ у управления и переносит часы к сроку своего кадра; вторая шагает следом за ней (по счёту сделанных шагов),
//! часы не двигает и своего срока не ждёт — поэтому её метка может опережать часы меньше чем на кадр.
//!
//! Конец сцены без повтора: дальше кадра нет, шаг тратится впустую — кадр не подаётся, часы стоят, панель видит
//! «держит последний кадр». Потраченный шаг не «выстрелит» потом, когда повтор включат.

use shell_contract::time_source::TimeSource;

use super::feeder::Feeder;
use super::transport::lock_director;
use crate::journal::StreamRole;

/// Что точный шаг говорит камере сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExactStep {
    /// Часы идут: шаг ни при чём, кадры подаются по срокам.
    ClockRuns,
    /// Часы стоят, и заказа нет: камера ждёт.
    Awaited,
    /// Часы стоят, и камера должна подать следующий кадр.
    Due,
}

impl Feeder {
    /// Ждёт ли эта камера своего шага. Тёплая камера сюда не заходит: у неё один кадр на сессию.
    pub(super) fn exact_step(&mut self) -> ExactStep {
        if !self.stage.time.is_frozen() {
            // Не повторённое до того, как часы пустили, не переносится на следующую заморозку.
            self.followed_steps = self.stage.transport.frozen_steps_done();
            return ExactStep::ClockRuns;
        }
        let due = match self.role {
            StreamRole::Primary => self.stage.transport.has_frozen_step(),
            StreamRole::Standby | StreamRole::Secondary => {
                self.followed_steps < self.stage.transport.frozen_steps_done()
            }
        };
        if due { ExactStep::Due } else { ExactStep::Awaited }
    }

    /// Свой шаг сделан: кадр подан или подавать нечего.
    pub(super) fn note_exact_step_done(&mut self) {
        if self.role == StreamRole::Primary {
            self.stage.transport.consume_frozen_step();
        } else {
            // Не дальше сделанного основной: часы могли остановить, пока кадр уже подавался без всякого шага.
            self.followed_steps = (self.followed_steps + 1).min(self.stage.transport.frozen_steps_done());
        }
    }

    /// Шаг заказан, а следующего кадра нет (конец сцены без повтора).
    pub(super) fn step_has_nowhere_to_go(&mut self) {
        lock_director(&self.source.director).set_exact_step(false);
        self.note_exact_step_done();
        if self.role == StreamRole::Primary {
            self.report_holding();
        }
        self.forget_follower_due();
        self.control.pause(self.stage.time.real_wait(std::time::Duration::ZERO));
    }
}
