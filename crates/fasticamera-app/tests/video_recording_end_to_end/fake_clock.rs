//! Поддельные часы стендов видеозаписи.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::{SystemTimeSource, TimeReadError, TimeSource};

#[derive(Debug)]
pub struct FakeClock(AtomicU64);

impl FakeClock {
    pub fn new(start_ns: i64) -> Self {
        Self(AtomicU64::new(start_ns as u64))
    }

    pub fn advance_ms(&self, ms: u64) {
        self.0.fetch_add(ms * 1_000_000, Ordering::SeqCst);
    }
}

/// Управляется только метка `BOOTTIME` (границы записи и сторож «камера молчит»); сроки потоков идут по настоящим
/// часам, как у стенда рендера рядом.
impl TimeSource for FakeClock {
    fn instant(&self) -> Instant {
        SystemTimeSource.instant()
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        SystemTimeSource.monotonic()
    }

    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
        Ok(BoottimeNanos::from_nanos(self.0.load(Ordering::SeqCst) as i64))
    }

    fn real_wait(&self, remaining: Duration) -> Duration {
        remaining
    }
}
