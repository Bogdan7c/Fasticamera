//! Часы журнала: `CLOCK_BOOTTIME` в наносекундах — та же шкала, что у времени сенсора кадра.
//!
//! Единственный `unsafe` crate-а живёт здесь: вызов `clock_gettime` через `libc`.
//!
//! Метки записей берутся через узкий порт [`JournalClock`]: в настольной сборке за ним часы сцены. Порт свой, а не
//! общий `shell-contract`: журнал — лист графа и словарь шва ему запрещён.

/// Часы меток журнала: шкала `BOOTTIME`, нс.
///
/// Приёмник зовёт их с потока отрисовки, поэтому реализация не ждёт, не берёт замков и не выделяет память. Значение
/// не убывает, но может стоять (сцена на паузе) и идти не в темпе настоящего.
pub trait JournalClock: Send + Sync {
    /// Момент «сейчас» на шкале BOOTTIME, нс.
    fn boottime_ns(&self) -> u64;
}

/// Момент «сейчас» на шкале BOOTTIME, нс. Не ждёт и не выделяет память: годится для потока отрисовки.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn boottime_ns() -> u64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` — живая локальная переменная нужного типа, указатель на неё валиден на время вызова;
    // `CLOCK_BOOTTIME` — допустимый идентификатор часов на Linux и Android.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) };
    if status != 0 {
        report_clock_failure_once();
        return 0;
    }
    (now.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(now.tv_nsec as u64)
}

/// Запасной вариант для хостов без `CLOCK_BOOTTIME`: время от первого обращения процесса. Метки
/// остаются монотонными, нужны только тестам на других ОС.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn boottime_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// `clock_gettime` с валидными аргументами не падает, но молча возвращать 0 нельзя: о сбое
/// сообщаем один раз за процесс (не на каждой записи).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn report_clock_failure_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::Relaxed) {
        tracing::error!("frame-journal: clock_gettime(CLOCK_BOOTTIME) failed, timestamps will be 0");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boottime_is_nonzero_and_monotonic() {
        let first = boottime_ns();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = boottime_ns();
        assert!(first > 0);
        assert!(second >= first + 1_000_000, "{first} -> {second}");
    }
}
