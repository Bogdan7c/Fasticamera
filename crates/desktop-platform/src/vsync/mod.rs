//! Такт экрана ПК (E152): аналог Choreographer телефона для `VsyncSource`.
//!
//! Два источника тиков:
//! * сигнал композитора «кадр показан» ([`VsyncFeed::frame_shown`]): инструмент зовёт его, когда
//!   оконная система сообщила о показе (в winit это `RedrawRequested` после `pre_present_notify`);
//! * запасной метроном (свой поток): Android-Choreographer тикает и без показа, поэтому рендер не
//!   должен вставать, когда окно свёрнуто или закрыто, а в режиме без окна метроном — единственный источник.
//!
//! Такт идёт по часам приложения (`PlatformParts::time`), как и обработка кадров: на скорости 4× тики идут вчетверо
//! чаще по настоящему времени, прыжок часов (предельный темп, точный шаг) даёт один тик, а не пачку пропущенных.
//! На замороженных часах обычных тиков нет: метроном раз в период настоящего времени просит перерисовать тот же миг
//! (`run_metronome`), чтобы рендер забирал кадры и отвечал на снимок экрана. Метроном спит столько, сколько велят
//! часы (`TimeSource::real_wait`), и проснувшись заново спрашивает время.
//!
//! Решения о тиках — в чистом ядре (`tick_core`), здесь — подписки, поток метронома и канал сигналов.
//! Остановка подписки (`Drop`) останавливает поток метронома и ждёт его конца.

mod refresh_rate;
mod step_ticks;
mod tick_core;

use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::vsync::{VsyncSlot, VsyncSource, VsyncSourceError, VsyncSubscription};

use crate::clock::MonotonicReader;
pub use refresh_rate::{InvalidRefreshRate, RefreshRate};
pub use step_ticks::StepTicks;
pub use tick_core::{CompositorSignalOutcome, MetronomeStep, VsyncCounters, VsyncMode};
use tick_core::{SharedCounters, TickCore};

/// Как настроен такт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsyncConfig {
    /// Частота монитора: из неё берётся период.
    pub refresh_rate: RefreshRate,
    /// Источники тиков.
    pub mode: VsyncMode,
}

/// Итог доставки сигнала композитора живым подпискам.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeedReport {
    /// Сколько подписок было живо. Ноль — сигнал никому не нужен (рендер не запущен или остановлен).
    pub subscriptions: usize,
    /// В скольких из них тик опубликован.
    pub published: usize,
    /// В скольких подавлен (предыдущий тик ближе полупериода).
    pub suppressed: usize,
}

type Registry = Arc<Mutex<Vec<Weak<TickCore>>>>;

/// Канал сигналов композитора: его держит инструмент окна. Дёшево клонируется.
#[derive(Clone)]
pub struct VsyncFeed {
    subscriptions: Registry,
}

impl VsyncFeed {
    /// Композитор сообщил, что кадр показан в момент `now` (те же часы, что у касаний).
    pub fn frame_shown(&self, now: MonotonicNanos) -> FeedReport {
        let mut subscriptions = self.subscriptions.lock().unwrap_or_else(PoisonError::into_inner);
        let mut report = FeedReport::default();
        // Мёртвые подписки (рендер остановился) убираются по пути.
        subscriptions.retain(|weak| match weak.upgrade() {
            Some(core) => {
                report.subscriptions += 1;
                match core.on_compositor_signal(now) {
                    CompositorSignalOutcome::Published => report.published += 1,
                    CompositorSignalOutcome::SuppressedTooClose => report.suppressed += 1,
                    CompositorSignalOutcome::IgnoredInMetronomeMode => {}
                }
                true
            }
            None => false,
        });
        report
    }
}

/// Источник vsync настольной платформы.
pub struct DesktopVsync {
    config: VsyncConfig,
    clock: Arc<MonotonicReader>,
    subscriptions: Registry,
    counters: Arc<SharedCounters>,
}

impl DesktopVsync {
    /// `time` — часы приложения: по ним стоят тики и сроки кадра.
    pub fn new(config: VsyncConfig, time: SharedTimeSource) -> Self {
        Self {
            config,
            clock: Arc::new(MonotonicReader::new(time)),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
            counters: Arc::new(SharedCounters::default()),
        }
    }

    /// Делает подписку видимой тем, кто тикает снаружи: композитору и водителю.
    fn register(&self, core: &Arc<TickCore>) {
        self.subscriptions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(core));
    }

    /// Канал сигналов композитора для инструмента окна.
    pub fn feed(&self) -> VsyncFeed {
        VsyncFeed {
            subscriptions: Arc::clone(&self.subscriptions),
        }
    }

    /// Тики для пошагового водителя: рабочие только в режиме [`VsyncMode::SteppedByDriver`].
    pub fn step_ticks(&self) -> StepTicks {
        StepTicks::new(
            Arc::clone(&self.subscriptions),
            Arc::clone(&self.clock),
            self.config.refresh_rate.period(),
        )
    }

    /// Сколько тиков дал каждый источник за всё время (диагностика).
    pub fn counters(&self) -> VsyncCounters {
        self.counters.snapshot()
    }
}

impl VsyncSource for DesktopVsync {
    fn start_vsync(&self) -> Result<VsyncSubscription, VsyncSourceError> {
        let slot = Arc::new(VsyncSlot::new());
        let core = Arc::new(TickCore::new(
            Arc::clone(&slot),
            self.config.mode,
            self.config.refresh_rate.period(),
            self.clock.now(),
            Arc::clone(&self.counters),
        ));
        if self.config.mode == VsyncMode::SteppedByDriver {
            self.register(&core);
            // Подписку держит только ядро: рендер ушёл — водителю больше некому тикать.
            return Ok(VsyncSubscription::new(slot, Box::new(core)));
        }
        let stop = Arc::new(StopSignal::default());
        let metronome = {
            let core = Arc::clone(&core);
            let stop = Arc::clone(&stop);
            let clock = Arc::clone(&self.clock);
            thread::Builder::new()
                .name("desktop-vsync".to_owned())
                .spawn(move || run_metronome(&core, &clock, &stop))
                .map_err(|error| VsyncSourceError::PlatformFailure {
                    reason: format!("поток метронома такта не создан: {error}"),
                })?
        };
        // Подписка видна сигналам композитора только после того, как метроном запущен.
        self.register(&core);
        Ok(VsyncSubscription::new(
            slot,
            Box::new(MetronomeGuard {
                stop,
                metronome: Some(metronome),
            }),
        ))
    }
}

/// Сигнал остановки потока метронома: флаг + пробуждение спящего.
#[derive(Default)]
struct StopSignal {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl StopSignal {
    fn request_stop(&self) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    /// Спит не дольше `duration`; `true`, если за это время (или раньше) попросили остановиться.
    fn sleep_or_stopped(&self, duration: Duration) -> bool {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        if *stopped {
            return true;
        }
        let (stopped, _) = self
            .wake
            .wait_timeout(stopped, duration)
            .unwrap_or_else(PoisonError::into_inner);
        *stopped
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Поток метронома: только спит и спрашивает ядро, что делать.
///
/// Остаток до срока — по часам приложения, а спать — по настоящим столько, сколько эти часы разрешают: после
/// пробуждения ядро заново сверяется с часами, поэтому ранний подъём не считается наступившим сроком.
///
/// На стоящих часах срок не наступит, но рендер обязан жить: забрать уже поданный кадр (иначе проигрыватель вечно
/// ждёт места в очереди и точный шаг не исполняется), показать его и ответить на снимок экрана. Поэтому раз в период
/// НАСТОЯЩЕГО времени он получает тик «перерисуй» с тем же временем кадра: для приложения не прошло ни наносекунды.
fn run_metronome(core: &TickCore, clock: &MonotonicReader, stop: &StopSignal) {
    // Сколько настоящего времени подряд часы приложения не двигались.
    let mut stood = Duration::ZERO;
    while !stop.is_stopped() {
        let now = clock.now();
        match core.metronome_step(now) {
            MetronomeStep::FireAt(frame_time) => {
                core.publish_metronome_tick(frame_time);
            }
            MetronomeStep::WaitFor(remaining) => {
                let wait = clock.time().real_wait(remaining);
                if stop.sleep_or_stopped(wait) {
                    break;
                }
                if clock.now() != now {
                    stood = Duration::ZERO;
                    continue;
                }
                stood += wait;
                if stood >= core.period() {
                    core.publish_redraw_tick(now);
                    stood = Duration::ZERO;
                }
            }
        }
    }
}

/// Останавливает метроном при уничтожении подписки и ждёт конец потока: за приложением потоков не остаётся.
struct MetronomeGuard {
    stop: Arc<StopSignal>,
    metronome: Option<JoinHandle<()>>,
}

impl Drop for MetronomeGuard {
    fn drop(&mut self) {
        self.stop.request_stop();
        if let Some(metronome) = self.metronome.take()
            && metronome.join().is_err()
        {
            tracing::error!(target: "desktop_platform::vsync", "поток метронома такта упал");
        }
    }
}

#[cfg(test)]
#[path = "vsync_tests.rs"]
mod tests;
