//! Ядро такта: решает, тикать или подавить, и публикует тики в ящик (`VsyncSlot`).
//!
//! Чистая логика под одним замком, без потоков и без сна: номер тика, время и источник последнего
//! тика меняются вместе, поэтому два источника (сигнал композитора и метроном) не могут выдать
//! тики вперемешку или с одинаковым номером. Поток метронома только спит и зовёт это ядро.
//!
//! Правила (E152):
//! * линия кадра одна: `expected_present = frame_time + период`, `deadline = frame_time + период / 2`;
//! * два тика подряд ближе, чем полпериода, не публикуются (второй считается подавленным);
//! * метроном тикает, только если сигналов композитора нет дольше полутора периодов (режим
//!   `CompositorWithFallback`) или всегда (режим `MetronomeOnly`), и не чаще раза в период;
//! * время тика метронома — по сетке (запланированный момент), а не момент пробуждения потока: так
//!   пробуждения с дрожанием не накапливают дрейф. Если с запланированного момента прошёл период или больше
//!   (поток проспал, часы приложения прыгнули), тик один, «сейчас», без пачки догоняющих.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use shell_contract::clock::MonotonicNanos;
use shell_contract::vsync::{FrameTimelines, VsyncSlot, VsyncTick, VsyncTimeline};

/// Откуда берутся тики.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VsyncMode {
    /// Тики от композитора (сигнал «кадр показан»); метроном подхватывает, когда сигналов нет.
    CompositorWithFallback,
    /// Только метроном: режим без окна, сигналов композитора нет вовсе.
    MetronomeOnly,
    /// Тики даёт пошаговый водитель ([`super::StepTicks`]): своего потока у такта нет, иначе тик приходил бы не между
    /// событиями сцены, а когда проснётся метроном.
    SteppedByDriver,
}

/// Диагностика такта: сколько тиков дал каждый источник (накопительно за все подписки).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VsyncCounters {
    /// Тиков от композитора.
    pub compositor_ticks: u64,
    /// Тиков от запасного метронома.
    pub metronome_ticks: u64,
    /// Тиков, подавленных из-за близости к предыдущему (ближе полупериода).
    pub suppressed_close_ticks: u64,
}

/// Общие счётчики (атомики: их читает любой поток).
#[derive(Debug, Default)]
pub(super) struct SharedCounters {
    compositor_ticks: AtomicU64,
    metronome_ticks: AtomicU64,
    suppressed_close_ticks: AtomicU64,
}

impl SharedCounters {
    pub(super) fn snapshot(&self) -> VsyncCounters {
        VsyncCounters {
            compositor_ticks: self.compositor_ticks.load(Ordering::Relaxed),
            metronome_ticks: self.metronome_ticks.load(Ordering::Relaxed),
            suppressed_close_ticks: self.suppressed_close_ticks.load(Ordering::Relaxed),
        }
    }
}

/// Что стало с сигналом композитора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositorSignalOutcome {
    /// Тик опубликован.
    Published,
    /// Тик подавлен: предыдущий был ближе полупериода.
    SuppressedTooClose,
    /// Режим без окна (метроном или водитель): сигналы композитора не нужны.
    IgnoredInMetronomeMode,
}

/// Что делать потоку метронома дальше.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetronomeStep {
    /// Пора тикать: время кадра этого тика.
    FireAt(MonotonicNanos),
    /// Ещё рано: спать столько.
    WaitFor(Duration),
}

#[derive(Debug)]
struct TickState {
    next_sequence: u64,
    /// Время кадра последнего опубликованного тика любого источника, нс.
    last_tick: Option<i64>,
    /// Время последнего сигнала композитора (даже подавленного: он доказывает, что композитор жив), нс.
    last_compositor_signal: Option<i64>,
}

/// Ядро такта одной подписки.
pub(super) struct TickCore {
    slot: Arc<VsyncSlot>,
    mode: VsyncMode,
    period_nanos: i64,
    /// Момент создания подписки, нс: «тишина» композитора до первого сигнала считается от него.
    started: i64,
    counters: Arc<SharedCounters>,
    state: Mutex<TickState>,
}

impl TickCore {
    pub(super) fn new(
        slot: Arc<VsyncSlot>,
        mode: VsyncMode,
        period: Duration,
        started: MonotonicNanos,
        counters: Arc<SharedCounters>,
    ) -> Self {
        Self {
            slot,
            mode,
            // Период в наносекундах: даже 1 мГц (1000 с) помещается в i64.
            period_nanos: i64::try_from(period.as_nanos()).unwrap_or(i64::MAX),
            started: started.as_nanos(),
            counters,
            state: Mutex::new(TickState {
                next_sequence: VsyncSlot::FIRST_SEQUENCE,
                last_tick: None,
                last_compositor_signal: None,
            }),
        }
    }

    /// Композитор сообщил «кадр показан» в момент `now`.
    pub(super) fn on_compositor_signal(&self, now: MonotonicNanos) -> CompositorSignalOutcome {
        if self.mode != VsyncMode::CompositorWithFallback {
            return CompositorSignalOutcome::IgnoredInMetronomeMode;
        }
        let now_nanos = now.as_nanos();
        let mut state = self.lock_state();
        // Сигнал доказывает, что композитор жив, даже если тик из него подавлен.
        state.last_compositor_signal = Some(now_nanos);
        if self.is_too_close(&state, now_nanos) {
            self.counters.suppressed_close_ticks.fetch_add(1, Ordering::Relaxed);
            return CompositorSignalOutcome::SuppressedTooClose;
        }
        self.publish_locked(&mut state, now_nanos);
        self.counters.compositor_ticks.fetch_add(1, Ordering::Relaxed);
        CompositorSignalOutcome::Published
    }

    /// Что делать метроному в момент `now`: тикать или спать.
    pub(super) fn metronome_step(&self, now: MonotonicNanos) -> MetronomeStep {
        let now_nanos = now.as_nanos();
        let state = self.lock_state();
        // Не чаще раза в период от последнего тика любого источника.
        let cadence_due = state
            .last_tick
            .unwrap_or(self.started)
            .saturating_add(self.period_nanos);
        // В режиме с композитором — ещё и тишина дольше полутора периодов.
        let silence_due = match self.mode {
            VsyncMode::MetronomeOnly | VsyncMode::SteppedByDriver => i64::MIN,
            VsyncMode::CompositorWithFallback => state
                .last_compositor_signal
                .unwrap_or(self.started)
                .saturating_add(self.period_nanos.saturating_add(self.period_nanos / 2)),
        };
        let due = cadence_due.max(silence_due);
        if now_nanos < due {
            let wait = u64::try_from(due - now_nanos).unwrap_or(0);
            return MetronomeStep::WaitFor(Duration::from_nanos(wait));
        }
        // Опоздали на период и больше: следующий по сетке тоже уже наступил, поэтому один тик «сейчас», без пачки
        // догоняющих (так же — после прыжка часов приложения ровно на два периода, кадр сцены 30 к/с).
        let frame_time = if now_nanos - due >= self.period_nanos {
            now_nanos
        } else {
            due
        };
        MetronomeStep::FireAt(MonotonicNanos::from_nanos(frame_time))
    }

    /// Публикует тик метронома со временем кадра `frame_time`. `false` — подавлен (композитор успел раньше).
    pub(super) fn publish_metronome_tick(&self, frame_time: MonotonicNanos) -> bool {
        let frame_nanos = frame_time.as_nanos();
        let mut state = self.lock_state();
        if self.is_too_close(&state, frame_nanos) {
            self.counters.suppressed_close_ticks.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.publish_locked(&mut state, frame_nanos);
        self.counters.metronome_ticks.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Период такта.
    pub(super) fn period(&self) -> Duration {
        Duration::from_nanos(u64::try_from(self.period_nanos).unwrap_or(0))
    }

    /// Тик «перерисуй» на стоящих часах: время кадра — стоящее «сейчас», поэтому правило полупериода не действует, а
    /// в счётчики источников тик не входит — время приложения не прошло.
    pub(super) fn publish_redraw_tick(&self, frame_time: MonotonicNanos) {
        let mut state = self.lock_state();
        self.publish_locked(&mut state, frame_time.as_nanos());
    }

    /// Ближе ли `frame_nanos` к последнему тику, чем полпериода (в том числе время «назад»).
    fn is_too_close(&self, state: &TickState, frame_nanos: i64) -> bool {
        state
            .last_tick
            .is_some_and(|last| frame_nanos.saturating_sub(last) < self.period_nanos / 2)
    }

    fn publish_locked(&self, state: &mut TickState, frame_nanos: i64) {
        let sequence = state.next_sequence;
        state.next_sequence += 1;
        state.last_tick = Some(frame_nanos);
        let timeline = VsyncTimeline {
            vsync_id: i64::try_from(sequence).unwrap_or(i64::MAX),
            expected_present: MonotonicNanos::from_nanos(frame_nanos.saturating_add(self.period_nanos)),
            // Половина периода на работу кадра: кадр, сданный позже, не успеет к показу.
            deadline: MonotonicNanos::from_nanos(frame_nanos.saturating_add(self.period_nanos / 2)),
        };
        // Публикация под замком ядра: номера в ящике растут строго по порядку выдачи.
        self.slot.publish(VsyncTick::from_timelines(
            sequence,
            MonotonicNanos::from_nanos(frame_nanos),
            FrameTimelines::only(timeline),
        ));
    }

    fn lock_state(&self) -> MutexGuard<'_, TickState> {
        // Состояние — числа; паника другого потока не оставляет его «полуобновлённым».
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "tick_core_tests.rs"]
mod tests;
