//! Отсчёт длительностей жеста по часам приложения.
//!
//! Приложение различает тап, удержание и щипок по СВОИМ часам. Если отмерять удержание настоящим временем, то на
//! скорости 4× «тап» длился бы четыре тапа, а на 0,25× долгое нажатие не состоялось бы. Поэтому агент ждёт по часам
//! приложения, а спит по настоящим столько, сколько эти часы разрешают.
//!
//! На стоящих часах (заморозка) жест невозможен: ожидание не висит, а кончается отказом [`ClockStands`].

use std::time::{Duration, Instant};

use shell_contract::time_source::TimeSource;
use shell_contract::turns::{Wait, driven_by_steps};

/// Сколько НАСТОЯЩЕГО времени часы приложения могут не двигаться, прежде чем ждать их признаётся бессмысленным.
const STALL_LIMIT: Duration = Duration::from_millis(500);
/// Самый короткий и самый долгий настоящий сон между проверками: без нижней границы остаток в наносекунды крутил бы
/// поток вхолостую, без верхней — стоящие часы не замечались бы вовремя.
const SHORTEST_SLEEP: Duration = Duration::from_micros(200);
const LONGEST_SLEEP: Duration = Duration::from_millis(20);

/// Часы приложения не идут.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("часы приложения стоят (время заморожено?): жесту не по чему отмеряться — unfreeze")]
pub struct ClockStands;

/// Дожидается, пока часы приложения дойдут до `deadline`.
pub(super) fn wait_until(time: &dyn TimeSource, deadline: Instant) -> Result<(), ClockStands> {
    let mut seen = time.instant();
    let mut moved_at = Instant::now();
    let waiting = Wait::begin();
    loop {
        let now = time.instant();
        if now >= deadline {
            return Ok(());
        }
        if now != seen {
            seen = now;
            moved_at = Instant::now();
        } else if !driven_by_steps() && moved_at.elapsed() >= STALL_LIMIT {
            // Под пошаговым водителем часы стоят между шагами всегда: это не заморозка, а чужой ход.
            return Err(ClockStands);
        }
        let real = time.real_wait(deadline.saturating_duration_since(now));
        waiting.pause(real.clamp(SHORTEST_SLEEP, LONGEST_SLEEP));
    }
}

/// Идут ли часы. Жест начинается только после этой проверки: нажатие с мгновенным отпусканием на стоящих часах
/// приложение приняло бы за настоящий тап.
pub(super) fn ensure_running(time: &dyn TimeSource) -> Result<(), ClockStands> {
    wait_until(time, time.instant() + Duration::from_nanos(1))
}

#[cfg(test)]
#[path = "app_clock_tests.rs"]
mod tests;
