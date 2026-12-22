//! Холостой опрос рабочего потока записи в пошаговом режиме (`sim-10`).
//!
//! Потоки муксера и звука не спят на одном ящике: они опрашивают кодер, микрофон и канал звука, и сон внутри
//! самого опроса (настоящее время порта) остановил бы очередь ходов. Поэтому в пошаговом режиме порт опрашивается без
//! ожидания, а круг, ничего не принёсший, отдаёт ход. На телефоне все методы — пустые.

use std::time::Duration;

use shell_contract::turns::{self, Wait};

/// Один на весь цикл опроса: по числу начатых ожиданий водитель видит, делал ли поток что-нибудь за ход.
pub(crate) struct StepPoll {
    /// `Some` только у потока, которого ведёт водитель.
    idle: Option<Wait>,
    progressed: bool,
}

impl StepPoll {
    /// Зовётся один раз перед циклом.
    pub(crate) fn begin() -> Self {
        Self {
            idle: turns::driven_by_steps().then(Wait::begin),
            progressed: true,
        }
    }

    /// Сколько ждать внутри порта: в живом режиме `live`, в пошаговом — нисколько.
    pub(crate) fn port_wait(&self, live: Duration) -> Duration {
        if self.idle.is_some() { Duration::ZERO } else { live }
    }

    /// Круг что-то принёс: следующий начинается сразу, без передачи хода.
    pub(crate) fn note_progress(&mut self) {
        self.progressed = true;
    }

    /// Начало очередного круга цикла. Пустой прошлый круг отдаёт ход (`live` — пауза после роспуска очереди).
    pub(crate) fn next_round(&mut self, live: Duration) {
        let Some(idle) = &mut self.idle else {
            return;
        };
        if self.progressed {
            // Новое ожидание отмечает водителю сделанное дело.
            *idle = Wait::begin();
        } else {
            idle.pause(live);
        }
        self.progressed = false;
    }
}

#[cfg(all(test, not(target_os = "android")))]
#[path = "stepped_poll_tests.rs"]
mod tests;
