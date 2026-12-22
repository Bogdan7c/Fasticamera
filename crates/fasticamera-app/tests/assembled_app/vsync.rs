//! Такт экрана ПК-платформы: настоящий поток, который публикует тики vsync ~100 Гц, пока жива подписка.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::vsync::{
    FrameTimelines, VsyncSlot, VsyncSource, VsyncSourceError, VsyncSubscription, VsyncTick, VsyncTimeline,
};

/// Период такта: ~100 Гц. Быстрее настоящих 60 Гц, чтобы тест был короче, но не быстрее, чем успевает RADV.
const TICK_PERIOD: Duration = Duration::from_millis(10);

/// Источник vsync на потоке-метрономе. Метки тактов — по часам приложения, как у настольной сборки; темп настоящий.
pub struct TickingVsync {
    pub time: SharedTimeSource,
}

impl VsyncSource for TickingVsync {
    fn start_vsync(&self) -> Result<VsyncSubscription, VsyncSourceError> {
        let slot = Arc::new(VsyncSlot::new());
        let stopped = Arc::new(AtomicBool::new(false));
        let ticker = {
            let time = Arc::clone(&self.time);
            let slot = Arc::clone(&slot);
            let stopped = Arc::clone(&stopped);
            thread::Builder::new()
                .name("pc-test-vsync".to_owned())
                .spawn(move || run_ticker(&slot, &stopped, &time))
                .map_err(|error| VsyncSourceError::PlatformFailure {
                    reason: format!("поток тактов не создан: {error}"),
                })?
        };
        // Подписка при уничтожении остановит поток-метроном и дождётся его конца: за приложением не остаётся потоков.
        Ok(VsyncSubscription::new(
            slot,
            Box::new(TickerGuard {
                stopped,
                ticker: Some(ticker),
            }),
        ))
    }
}

/// Публикует тики, пока не попросят остановиться.
fn run_ticker(slot: &VsyncSlot, stopped: &AtomicBool, time: &SharedTimeSource) {
    let period_nanos = i64::try_from(TICK_PERIOD.as_nanos()).unwrap_or(i64::MAX);
    let mut sequence = VsyncSlot::FIRST_SEQUENCE;
    while !stopped.load(Ordering::Acquire) {
        thread::sleep(TICK_PERIOD);
        let frame_time = time.monotonic().expect("часы читаются").as_nanos();
        let timeline = VsyncTimeline {
            vsync_id: i64::try_from(sequence).unwrap_or(i64::MAX),
            expected_present: MonotonicNanos::from_nanos(frame_time + period_nanos),
            deadline: MonotonicNanos::from_nanos(frame_time + period_nanos / 2),
        };
        slot.publish(VsyncTick::from_timelines(
            sequence,
            MonotonicNanos::from_nanos(frame_time),
            FrameTimelines::only(timeline),
        ));
        sequence += 1;
    }
}

/// Останавливает метроном при уничтожении подписки.
struct TickerGuard {
    stopped: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
}

impl Drop for TickerGuard {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(ticker) = self.ticker.take()
            && ticker.join().is_err()
        {
            eprintln!("поток тактов упал при остановке");
        }
    }
}
