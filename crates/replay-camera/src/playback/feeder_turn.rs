//! Один ход потока подачи: работа, потом сон.
//!
//! Под пошаговым водителем (`shell_contract::turns`) сон отдаёт ход, а по новому ожиданию водитель узнаёт, что поток
//! что-то сделал. Поэтому ожидание «дел нет» живёт, пока поток бездействует, и заводится заново только после дела.

use std::time::Duration;

use shell_contract::turns;

use super::feeder::Feeder;

impl Feeder {
    /// Сделано что-то, что видят другие потоки: следующий сон начнёт новое ожидание.
    pub(super) fn note_work(&mut self) {
        self.idle = None;
    }

    /// Поспать `timeout` (или до нового приказа) после этого шага.
    pub(super) fn pause(&mut self, timeout: Duration) {
        self.rest = Some(timeout);
    }

    /// Один шаг подачи; `false` — пора выходить. Сон — только здесь, после всего остального: заказ водителя приходит,
    /// пока поток спит, и исполняется следующим шагом.
    pub(super) fn step(&mut self) -> bool {
        let stepped = self.is_stepped();
        if stepped {
            self.open_step();
        }
        let alive = self.advance();
        if stepped {
            self.close_step();
        }
        if let Some(timeout) = self.rest.take()
            && alive
        {
            let wait = self.idle.get_or_insert_with(turns::Wait::begin);
            self.control.pause(wait, timeout);
        }
        alive
    }
}
