//! Настоящие часы настольной сборки: `CLOCK_MONOTONIC` — те же часы, что у касаний и тиков на телефоне.

use std::sync::atomic::{AtomicI64, Ordering};

use fasticamera::clock_offset::monotonic_now;
use shell_contract::clock::MonotonicNanos;

use crate::clock::MonotonicClock;

/// `CLOCK_MONOTONIC` процесса. Сбой чтения часов (с верными аргументами ядро его не допускает) не прячется:
/// он пишется в журнал процесса, а время берётся последним прочитанным — часы не идут назад.
#[derive(Debug, Default)]
pub struct SystemMonotonicClock {
    /// Последнее прочитанное значение, нс.
    last_nanos: AtomicI64,
}

impl MonotonicClock for SystemMonotonicClock {
    fn now(&self) -> MonotonicNanos {
        match monotonic_now() {
            Ok(now) => {
                self.last_nanos.fetch_max(now.as_nanos(), Ordering::AcqRel);
                now
            }
            Err(error) => {
                tracing::error!(target: "fasticamera::desktop", %error, "часы CLOCK_MONOTONIC не прочитались");
                MonotonicNanos::from_nanos(self.last_nanos.load(Ordering::Acquire))
            }
        }
    }
}
