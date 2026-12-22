//! Порт часов: откуда приложение узнаёт «сейчас» (план flight-recorder, `sim-09`, E55).
//!
//! Всё, что РЕШАЕТ по времени (сроки, темп, метки записи), спрашивает время здесь. На телефоне за портом настоящие
//! часы ([`SystemTimeSource`]), в настольной сборке — часы сцены: у них бывают скорость, заморозка и шаг.
//!
//! Мимо порта, по настоящим часам, идут только две вещи, и проверка границ держит их список поимённо:
//! * замеры длительности для диагностики («сколько работал шаг»);
//! * ожидания настоящего железа и системы: видеокарта, диск, сеть, завершение потока.
//!
//! Три шкалы порта описывают ОДИН момент и идут одним темпом:
//! * [`TimeSource::instant`] — сроки внутри процесса (та же шкала, что `MONOTONIC`, но без абсолютного значения);
//! * [`TimeSource::monotonic`] — касания и тики экрана;
//! * [`TimeSource::boottime`] — метки сенсора, датчиков, звука и журнала.
//!
//! Настенное время (имена файлов, EXIF) в порт не входит: это дата, а не ход времени.

use std::fmt::Debug;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::clock::{BoottimeNanos, MonotonicNanos};

/// Часы не прочитались. С верными аргументами `clock_gettime` не отказывает, но итог не глотается: вызывающий сам
/// выбирает безопасное поведение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("clock_gettime({clock}) отказал, errno {errno}")]
pub struct TimeReadError {
    /// Имя часов для лога.
    pub clock: &'static str,
    pub errno: i32,
}

/// Источник времени приложения.
///
/// Время не убывает никогда, но может стоять и может идти быстрее или медленнее настоящего. Поэтому нельзя:
/// * спать `срок − сейчас` одним куском — спрашивайте [`TimeSource::real_wait`] и перепроверяйте срок в цикле;
/// * сравнивать `Instant` порта с `Instant::now()`: это разные часы.
pub trait TimeSource: Send + Sync + Debug {
    /// Текущий момент для сроков.
    fn instant(&self) -> Instant;

    /// Текущий момент на шкале `CLOCK_MONOTONIC`.
    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError>;

    /// Текущий момент на шкале `CLOCK_BOOTTIME`.
    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError>;

    /// Сколько спать ПО НАСТОЯЩИМ часам, если до срока осталось `remaining` по часам порта.
    ///
    /// Настоящие часы возвращают `remaining` как есть. Часы сцены могут вернуть меньше: скорость сменится, время
    /// прыгнет или встанет, пока поток спит. Проснувшись, поток обязан заново спросить время.
    fn real_wait(&self, remaining: Duration) -> Duration;
}

/// Часы, общие для всех потоков приложения.
pub type SharedTimeSource = Arc<dyn TimeSource>;

/// Настоящие часы Linux и Android.
///
/// Реализация одна на обе платформы: системный вызов у них общий, а вторая копия могла бы разойтись с первой.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTimeSource;

impl SystemTimeSource {
    /// Настоящие часы в виде, который принимают владельцы сроков.
    pub fn shared() -> SharedTimeSource {
        Arc::new(Self)
    }
}

impl TimeSource for SystemTimeSource {
    fn instant(&self) -> Instant {
        Instant::now()
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        read_clock_nanos(libc::CLOCK_MONOTONIC, "CLOCK_MONOTONIC").map(MonotonicNanos::from_nanos)
    }

    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
        read_clock_nanos(libc::CLOCK_BOOTTIME, "CLOCK_BOOTTIME").map(BoottimeNanos::from_nanos)
    }

    fn real_wait(&self, remaining: Duration) -> Duration {
        remaining
    }
}

/// Одно чтение часов `clock_id` в наносекундах.
#[expect(
    clippy::useless_conversion,
    reason = "на 64-битных целях tv_sec и tv_nsec уже i64, на 32-битных нет: преобразование нужно для переносимости"
)]
fn read_clock_nanos(clock_id: libc::clockid_t, clock: &'static str) -> Result<i64, TimeReadError> {
    let mut reading = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `reading` — живая локальная переменная нужного типа, `clock_gettime` пишет только в неё.
    let status = unsafe { libc::clock_gettime(clock_id, &mut reading) };
    if status != 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        return Err(TimeReadError { clock, errno });
    }
    Ok(i64::from(reading.tv_sec)
        .saturating_mul(1_000_000_000)
        .saturating_add(i64::from(reading.tv_nsec)))
}

/// Часы, которые двигает сам тест: время стоит, пока тест его не сдвинет.
#[cfg(any(test, feature = "fake-time"))]
pub mod fake {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Самый долгий настоящий сон ждущего: тест двигает время, никого не будя, поэтому ждущие перепроверяют сами.
    const RECHECK: Duration = Duration::from_millis(1);

    /// Ручные часы. Клоны через `Arc` показывают одно время.
    #[derive(Debug)]
    pub struct ManualTimeSource {
        origin: Instant,
        monotonic_origin_ns: i64,
        boottime_origin_ns: i64,
        elapsed_ns: AtomicU64,
    }

    impl ManualTimeSource {
        /// Часы, у которых `MONOTONIC` и `BOOTTIME` начинаются с этих значений (на телефоне они разные).
        pub fn starting_at(monotonic: MonotonicNanos, boottime: BoottimeNanos) -> Arc<Self> {
            Arc::new(Self {
                origin: Instant::now(),
                monotonic_origin_ns: monotonic.as_nanos(),
                boottime_origin_ns: boottime.as_nanos(),
                elapsed_ns: AtomicU64::new(0),
            })
        }

        /// Сдвигает время вперёд сразу на всех трёх шкалах.
        pub fn advance(&self, step: Duration) {
            let step_ns = u64::try_from(step.as_nanos()).unwrap_or(u64::MAX);
            self.elapsed_ns.fetch_add(step_ns, Ordering::SeqCst);
        }

        fn elapsed(&self) -> u64 {
            self.elapsed_ns.load(Ordering::SeqCst)
        }
    }

    impl TimeSource for ManualTimeSource {
        fn instant(&self) -> Instant {
            self.origin + Duration::from_nanos(self.elapsed())
        }

        fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
            Ok(MonotonicNanos::from_nanos(
                self.monotonic_origin_ns.saturating_add_unsigned(self.elapsed()),
            ))
        }

        fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
            Ok(BoottimeNanos::from_nanos(
                self.boottime_origin_ns.saturating_add_unsigned(self.elapsed()),
            ))
        }

        fn real_wait(&self, remaining: Duration) -> Duration {
            remaining.min(RECHECK)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::ManualTimeSource;
    use super::*;

    #[test]
    fn system_scales_describe_one_moment_and_move_together() {
        let time = SystemTimeSource;
        let before = (
            time.instant(),
            time.monotonic().expect("MONOTONIC"),
            time.boottime().expect("BOOTTIME"),
        );
        std::thread::sleep(Duration::from_millis(20));
        let after = (
            time.instant(),
            time.monotonic().expect("MONOTONIC"),
            time.boottime().expect("BOOTTIME"),
        );
        let passed = i64::try_from((after.0 - before.0).as_nanos()).expect("мало");
        assert!(passed >= 20_000_000, "{passed}");
        // Допуск — на вытеснение потока между чтениями: шкалы обязаны идти вместе, а не совпасть до наносекунды.
        let tolerance_ns = 15_000_000;
        let monotonic = after.1.as_nanos() - before.1.as_nanos();
        let boottime = after.2.as_nanos() - before.2.as_nanos();
        assert!((monotonic - passed).abs() < tolerance_ns, "{monotonic} против {passed}");
        assert!((boottime - passed).abs() < tolerance_ns, "{boottime} против {passed}");
    }

    #[test]
    fn system_wait_is_not_cut_into_pieces() {
        // На телефоне поток спит ровно до срока, как спал до порта: лишних пробуждений порт не добавляет.
        let remaining = Duration::from_millis(1500);
        assert_eq!(SystemTimeSource.real_wait(remaining), remaining);
    }

    #[test]
    fn manual_time_stands_until_moved_and_moves_every_scale() {
        let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(5), BoottimeNanos::from_nanos(900));
        let start = time.instant();
        std::thread::sleep(Duration::from_millis(3));
        assert_eq!(time.instant(), start);
        time.advance(Duration::from_nanos(40));
        assert_eq!(time.instant() - start, Duration::from_nanos(40));
        assert_eq!(time.monotonic(), Ok(MonotonicNanos::from_nanos(45)));
        assert_eq!(time.boottime(), Ok(BoottimeNanos::from_nanos(940)));
    }
}
