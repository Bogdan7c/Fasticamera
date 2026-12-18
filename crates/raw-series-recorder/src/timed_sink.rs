//! Приёмник файла кадров с часами: сколько времени ушло на настоящую запись на накопитель.
//!
//! Зачем: поток записи делает при кадре и другую работу (капля ответа, строка индекса, новый сегмент), а при
//! замере цены сцены надо отличить «накопитель не успевает» от «писатель занят прочим». Вызов записи кадра целиком
//! меряет стадия B, а время внутри `write`/`flush`/`sync` приёмника — эти часы: стадия B снимает их после каждого
//! кадра и получает долю накопителя без вмешательства в формат (`raw-series`).

use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use raw_series::{DurableWrite, FramesWriteMode, WriteAlignment};

/// Накопленное время внутри вызовов приёмника с прошлого снятия.
#[derive(Debug, Default)]
pub(crate) struct StorageClock {
    nanos: AtomicU64,
}

impl StorageClock {
    fn add(&self, spent: Duration) {
        let nanos = u64::try_from(spent.as_nanos()).unwrap_or(u64::MAX);
        self.nanos.fetch_add(nanos, Ordering::AcqRel);
    }

    /// Забирает накопленное и обнуляет часы: следующий кадр меряется с нуля.
    pub(crate) fn take(&self) -> Duration {
        Duration::from_nanos(self.nanos.swap(0, Ordering::AcqRel))
    }
}

/// Приёмник, который складывает время своих вызовов в [`StorageClock`].
pub(crate) struct TimedSink {
    inner: Box<dyn DurableWrite + Send>,
    clock: Arc<StorageClock>,
}

impl TimedSink {
    pub(crate) fn new(inner: Box<dyn DurableWrite + Send>, clock: Arc<StorageClock>) -> Self {
        Self { inner, clock }
    }

    /// Выполняет вызов приёмника и относит его время к накопителю.
    fn timed<Output>(&mut self, call: impl FnOnce(&mut Box<dyn DurableWrite + Send>) -> Output) -> Output {
        let started = Instant::now();
        let output = call(&mut self.inner);
        self.clock.add(started.elapsed());
        output
    }
}

impl Write for TimedSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.timed(|inner| inner.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.timed(|inner| inner.flush())
    }
}

impl DurableWrite for TimedSink {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.timed(|inner| inner.sync_to_storage())
    }

    fn alignment(&self) -> WriteAlignment {
        self.inner.alignment()
    }

    fn write_mode(&self) -> FramesWriteMode {
        self.inner.write_mode()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Приёмник, который «пишет» медленно: настоящий сон внутри `write`.
    struct SlowSink {
        delay: Duration,
        written: Vec<u8>,
    }

    impl Write for SlowSink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            std::thread::sleep(self.delay);
            self.written.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl DurableWrite for SlowSink {
        fn sync_to_storage(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_clock_collects_time_spent_inside_sink_calls_and_restarts_after_take() {
        let clock = Arc::new(StorageClock::default());
        let mut sink = TimedSink::new(
            Box::new(SlowSink {
                delay: Duration::from_millis(10),
                written: Vec::new(),
            }),
            Arc::clone(&clock),
        );

        sink.write_all(b"frame").expect("запись");
        sink.write_all(b"frame").expect("запись");
        let first = clock.take();
        let after_take = clock.take();

        assert!(first >= Duration::from_millis(20), "два вызова по 10 мс: {first:?}");
        assert_eq!(after_take, Duration::ZERO, "часы обнулены после снятия");
    }

    #[test]
    fn the_sink_passes_bytes_and_properties_through_unchanged() {
        let clock = Arc::new(StorageClock::default());
        let mut sink = TimedSink::new(
            Box::new(SlowSink {
                delay: Duration::ZERO,
                written: Vec::new(),
            }),
            clock,
        );

        let accepted = sink.write(b"abc").expect("запись");

        assert_eq!(accepted, 3);
        assert_eq!(sink.alignment(), WriteAlignment::Unaligned);
        assert!(sink.sync_to_storage().is_ok());
    }
}
