//! Темп прогона: сколько настоящего времени пропустить между шагами.
//!
//! Единственное место водителя, где читаются настоящие часы. На результат темп не влияет: часы приложения двигает
//! водитель, а здесь он только ждёт.

use std::thread;
use std::time::Instant;

use shell_contract::clock::BoottimeNanos;

use super::driver::elapsed;

/// С какой скоростью проходят шаги. На результат не влияет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StepPace {
    /// Без пауз: следующий шаг сразу после тишины.
    Unlimited,
    /// Не быстрее часов сцены, умноженных на число.
    Paced(f64),
}

/// Сдерживает шаги до заказанного темпа.
pub(super) struct Pacer {
    pace: StepPace,
    /// Пара «момент сцены — настоящий момент», от которой считается темп.
    origin: Option<(BoottimeNanos, Instant)>,
}

impl Pacer {
    pub(super) fn new(pace: StepPace) -> Self {
        Self { pace, origin: None }
    }

    pub(super) fn wait_for(&mut self, at: BoottimeNanos) {
        let StepPace::Paced(speed) = self.pace else { return };
        let (scene_origin, real_origin) = *self.origin.get_or_insert_with(|| (at, Instant::now()));
        let due = real_origin + elapsed(scene_origin, at).div_f64(speed);
        thread::sleep(due.saturating_duration_since(Instant::now()));
    }
}
