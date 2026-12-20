//! Поток чтения тока `fasticamera-journal-current`: цикл «журнал включён? → прочитать → записать → ждать».
//!
//! Поток держит только СЛАБУЮ ссылку на общее состояние: когда не осталось ни одного владельца, он выходит сам.
//! Сильную ссылку он берёт на время одного шага и отпускает перед сном.

use std::sync::Weak;
use std::thread;
use std::time::{Duration, Instant};

use frame_journal::record::BaseRecord;
use shell_contract::power::BatteryStateError;

use super::super::environment::warn_turn;
use super::mapping::battery_current_of;
use super::sampler::{Attached, Shared};

const LOG_TARGET: &str = "fasticamera::flight_recorder";

/// Сетка чтения: узлы идут с шагом периода от первого чтения; опоздавший поток не догоняет пропущенное, а берёт
/// следующий узел и считает пропущенные.
#[derive(Debug, Clone, Copy)]
pub(super) struct Schedule {
    next: Instant,
    period: Duration,
}

impl Schedule {
    /// Первый узел — прямо сейчас.
    pub(super) fn start(now: Instant, period: Duration) -> Self {
        Self { next: now, period }
    }

    /// Сдвигает сетку после чтения в момент `now`: возвращает, сколько ждать до следующего узла и сколько узлов
    /// пропущено (поток опоздал).
    pub(super) fn advance(&mut self, now: Instant) -> (Duration, u64) {
        let mut next = self.next + self.period;
        let mut missed = 0;
        if next <= now {
            // Сколько узлов целиком осталось позади: арифметикой, а не циклом (поток мог спать часами).
            let behind = now.duration_since(next);
            missed = u64::try_from(behind.as_nanos() / self.period.as_nanos().max(1))
                .unwrap_or(u64::MAX)
                .saturating_add(1);
            next = now + self.period;
        }
        self.next = next;
        (next.saturating_duration_since(now), missed)
    }
}

/// Сбои подряд: лог на первом и на каждом `warn_every`-м, восстановление — отдельной строкой.
#[derive(Default)]
struct FailureStreak {
    consecutive: u64,
}

/// Цикл потока. Выходит, когда журнал выключен, владельцев не осталось или источник пропал.
pub(super) fn run_worker(weak: &Weak<Shared>) {
    let Some(mut schedule) = weak.upgrade().and_then(|shared| {
        shared
            .attached
            .get()
            .map(|attached| Schedule::start(Instant::now(), attached.settings.period))
    }) else {
        return;
    };
    let mut streak = FailureStreak::default();
    loop {
        let Some(shared) = weak.upgrade() else {
            tracing::debug!(target: LOG_TARGET, "поток чтения тока батареи вышел: владельцев нет");
            return;
        };
        if shared.retire_if_journal_off() {
            tracing::debug!(target: LOG_TARGET, "поток чтения тока батареи вышел: журнал выключен");
            return;
        }
        let Some(attached) = shared.attached.get() else {
            shared.retire_unconditionally();
            return;
        };
        read_and_emit(&shared, attached, &mut streak);
        let (pause, missed) = schedule.advance(Instant::now());
        if missed > 0 {
            shared.count_missed_ticks(missed);
        }
        // Сильную ссылку не держим на время сна.
        drop(shared);
        thread::sleep(pause);
    }
}

/// Одно чтение → одна запись. Сбой записи не даёт: он считается и пишется в лог.
fn read_and_emit(shared: &Shared, attached: &Attached, streak: &mut FailureStreak) {
    let convention = attached.settings.convention;
    match attached.source.battery_sample_now(convention.unit) {
        Ok(sample) => {
            shared
                .sink
                .emit_base(|| BaseRecord::BatteryCurrent(battery_current_of(&sample, convention.declared_sign)));
            shared.count_emitted();
            if streak.consecutive != 0 {
                tracing::info!(target: LOG_TARGET, failed_in_a_row = streak.consecutive, "чтение тока батареи восстановилось");
                streak.consecutive = 0;
            }
        }
        Err(error) => {
            shared.count_read_failure();
            streak.consecutive += 1;
            if warn_turn(streak.consecutive, attached.settings.warn_every) {
                log_read_failure(&error, streak.consecutive);
            }
        }
    }
}

/// «Платформа не подключена» — ожидаемо между Activity (предупреждение), остальное — дефект (ошибка).
fn log_read_failure(error: &BatteryStateError, in_a_row: u64) {
    match error {
        BatteryStateError::NotAttached => {
            tracing::warn!(target: LOG_TARGET, in_a_row, %error, "ток батареи для журнала не прочитан: отсчёта нет");
        }
        BatteryStateError::PlatformCallFailed { .. } | BatteryStateError::Malformed { .. } => {
            tracing::error!(target: LOG_TARGET, in_a_row, %error, "ток батареи для журнала не прочитан: отсчёта нет");
        }
    }
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
