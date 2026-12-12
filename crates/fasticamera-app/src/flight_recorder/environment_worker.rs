//! Поток чтения батареи журнала (`fasticamera-journal-power`): единственное место, где журнал зовёт систему ради
//! питания. Цикл берёт задания из ящика по одному: показание нагрева → чтение батареи → `power_sample`;
//! просьба прочитать для заголовка; метка «всё до меня обработано».
//!
//! Поток подключается к JVM сам при первом чтении (`call_platform` оболочки), отдельного подключения здесь нет.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;

use frame_journal::record::BaseRecord;
use shell_contract::power::{BatteryState, BatteryStateError, BatteryStateSource};
use shell_contract::thermal::ThermalReading;

use super::environment::{SamplerState, warn_turn};
use super::environment_mapping::power_sample_of;

const LOG_TARGET: &str = "fasticamera::flight_recorder";

/// Задание потоку чтения.
pub(super) enum Job {
    /// Показание монитора нагрева: прочитать батарею и записать `power_sample`.
    Sample(ThermalReading),
    /// Журнал включился: если кэш батареи не свежий, прочитать её ОДИН раз ради кэша. Запись `power_sample` не
    /// пишется: она только на показание монитора (FR24). Так старт записи берёт готовое состояние и не ждёт.
    WarmCache,
    /// Все предыдущие задания обработаны (тесты, остановка).
    Flush(SyncSender<()>),
}

/// Всё, что нужно потоку: общее состояние, источник и учёт повторов сбоя.
pub(super) struct WorkerContext {
    state: Arc<SamplerState>,
    source: Arc<dyn BatteryStateSource>,
    warn_every: u64,
    /// Старше этого кэш считается несвежим (та же граница, что у заголовка).
    max_cache_age: Duration,
}

impl WorkerContext {
    pub(super) fn new(
        state: Arc<SamplerState>,
        source: Arc<dyn BatteryStateSource>,
        warn_every: u64,
        max_cache_age: Duration,
    ) -> Self {
        Self {
            state,
            source,
            warn_every,
            max_cache_age,
        }
    }
}

/// Сбои подряд одного вида: лог на первом и на каждом `warn_every`-м, восстановление — отдельной строкой.
#[derive(Default)]
struct FailureStreak {
    consecutive: u64,
}

/// Цикл потока: живёт, пока жив ящик (последний клон выборки закрывает его).
pub(super) fn run_worker(context: &WorkerContext, mailbox: &Receiver<Job>) {
    let mut streak = FailureStreak::default();
    for job in mailbox {
        match job {
            Job::Sample(reading) => write_sample(context, &mut streak, &reading),
            Job::WarmCache => warm_cache(context, &mut streak),
            Job::Flush(reply) => {
                if reply.send(()).is_err() {
                    tracing::debug!(target: LOG_TARGET, "метка обработки получена после ухода ждущего");
                }
            }
        }
    }
    tracing::debug!(target: LOG_TARGET, "поток чтения батареи для журнала вышел");
}

/// Одно показание → одна запись. Журнал выключили, пока показание лежало в ящике, — батарея не читается.
fn write_sample(context: &WorkerContext, streak: &mut FailureStreak, reading: &ThermalReading) {
    if !context.state.sink.is_base_active() {
        return;
    }
    let battery = read_battery(context, streak);
    context
        .state
        .sink
        .emit_base(|| BaseRecord::PowerSample(power_sample_of(reading, battery.as_ref())));
    context.state.count_emitted_sample();
}

/// Прогрев кэша: журнал мог выключиться, пока задание лежало в ящике, а кэш — успеть обновиться показанием.
fn warm_cache(context: &WorkerContext, streak: &mut FailureStreak) {
    if !context.state.sink.is_base_active() || context.state.fresh_battery(context.max_cache_age).is_some() {
        return;
    }
    // Результат нужен только кэшу и учёту сбоев: оба внутри `read_battery`.
    let _ = read_battery(context, streak);
}

/// Читает батарею, обновляет кэш и учёт сбоев. Сбой — `None`, посчитан и записан в лог.
fn read_battery(context: &WorkerContext, streak: &mut FailureStreak) -> Option<BatteryState> {
    match context.source.battery_state_now() {
        Ok(state) => {
            context.state.remember_battery(state);
            if streak.consecutive != 0 {
                tracing::info!(target: LOG_TARGET, failed_in_a_row = streak.consecutive, "чтение батареи восстановилось");
                streak.consecutive = 0;
            }
            Some(state)
        }
        Err(error) => {
            context.state.count_battery_read_failure();
            streak.consecutive += 1;
            if warn_turn(streak.consecutive, context.warn_every) {
                log_read_failure(&error, streak.consecutive);
            }
            None
        }
    }
}

/// «Платформа не подключена» — ожидаемо между Activity (предупреждение), остальное — дефект (ошибка).
fn log_read_failure(error: &BatteryStateError, in_a_row: u64) {
    match error {
        BatteryStateError::NotAttached => {
            tracing::warn!(target: LOG_TARGET, in_a_row, %error, "батарея для журнала не прочитана: power_sample с unknown");
        }
        BatteryStateError::PlatformCallFailed { .. } | BatteryStateError::Malformed { .. } => {
            tracing::error!(target: LOG_TARGET, in_a_row, %error, "батарея для журнала не прочитана: power_sample с unknown");
        }
    }
}
