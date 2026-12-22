//! Смещение между часами `BOOTTIME` и `MONOTONIC`: мост для замера задержки «сенсор -> дисплей».
//!
//! Метка сенсора кадра (`SENSOR_TIMESTAMP`) идёт в шкале `CLOCK_BOOTTIME`, а реальный момент показа
//! кадра на экране (`VK_GOOGLE_display_timing`) — в `CLOCK_MONOTONIC`. Эти часы расходятся на время,
//! проведённое телефоном во сне, и молча сравнивать их нельзя (`shell_contract::clock`). Мост —
//! смещение `BOOTTIME - MONOTONIC`, измеренное в один момент: пока телефон не засыпает, оно
//! постоянно, а во время замера экран включён.
//!
//! * [`ClockOffset`] — чистое значение с арифметикой, тестируется без телефона;
//! * [`ClockOffsetSource`] — узкий контракт «дай смещение» (в тестах подставляется fake);
//! * [`PortClocks`] — боевая реализация поверх часов приложения (порт `shell_contract::time_source`): на телефоне
//!   за ним `clock_gettime`, в настольной сборке — часы сцены. Своего системного вызова здесь нет (`sim-09`).

use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::{SharedTimeSource, SystemTimeSource, TimeReadError, TimeSource};

/// Смещение `BOOTTIME - MONOTONIC` в наносекундах, измеренное в один момент.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockOffset {
    boottime_minus_monotonic_nanos: i64,
}

impl ClockOffset {
    /// Смещение по двум показаниям, снятым в один и тот же момент.
    pub fn between(boottime: BoottimeNanos, monotonic: MonotonicNanos) -> Self {
        Self {
            boottime_minus_monotonic_nanos: boottime.as_nanos().saturating_sub(monotonic.as_nanos()),
        }
    }

    /// Тот же момент времени в шкале `BOOTTIME`.
    pub fn monotonic_to_boottime(self, monotonic: MonotonicNanos) -> BoottimeNanos {
        BoottimeNanos::from_nanos(monotonic.as_nanos().saturating_add(self.boottime_minus_monotonic_nanos))
    }
}

/// Источник смещения часов (на телефоне — системные часы, в тестах — fake).
pub trait ClockOffsetSource: Send + Sync {
    /// Свежее смещение. Ошибка чтения — значение, а не паника: замер задержки тогда честно
    /// сообщает «недоступно».
    fn sample_offset(&self) -> Result<ClockOffset, TimeReadError>;
}

/// Часы приложения как источник смещения: обе шкалы читаются у одного порта.
#[derive(Debug, Clone)]
pub struct PortClocks {
    time: SharedTimeSource,
}

impl PortClocks {
    pub fn new(time: SharedTimeSource) -> Self {
        Self { time }
    }

    /// Настоящие часы устройства — для сервисов без приложения (отсоединённый поток кадров, тесты).
    pub fn system() -> Self {
        Self::new(SystemTimeSource::shared())
    }

    /// Одна вилка чтений порта.
    fn read_bracket(&self) -> Result<ClockBracket, TimeReadError> {
        let monotonic_before = self.time.monotonic()?.as_nanos();
        let boottime = self.time.boottime()?.as_nanos();
        let monotonic_after = self.time.monotonic()?.as_nanos();
        Ok(ClockBracket {
            monotonic_before,
            boottime,
            monotonic_after,
        })
    }
}

/// Сколько «вилок» `MONOTONIC → BOOTTIME → MONOTONIC` снимать за одно смещение.
///
/// Ошибка смещения — половина зазора между двумя чтениями `MONOTONIC`. Обычно это единицы
/// микросекунд, но если поток вытеснили посреди вилки (нагруженный ПК, фоновые потоки телефона),
/// зазор вырастает до миллисекунд — и смещение, а с ним и замер задержки «сенсор → экран», уплывает
/// (найдено в 07: тест смещения изредка падал под параллельными GPU-тестами). Из нескольких вилок
/// берём самую тесную: вероятность вытеснения во всех пяти подряд пренебрежимо мала, а цена —
/// 15 вызовов `clock_gettime` (vDSO, доли микросекунды каждый).
const CLOCK_BRACKET_ATTEMPTS: usize = 5;

/// Одна вилка чтений: `MONOTONIC` до, `BOOTTIME`, `MONOTONIC` после (нс).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClockBracket {
    monotonic_before: i64,
    boottime: i64,
    monotonic_after: i64,
}

impl ClockBracket {
    /// Зазор между чтениями `MONOTONIC`: удвоенная граница ошибки смещения.
    fn gap_nanos(self) -> i64 {
        self.monotonic_after.saturating_sub(self.monotonic_before)
    }

    /// Смещение по середине вилки: ошибка от времени между чтениями делится пополам.
    fn offset(self) -> ClockOffset {
        let monotonic_middle = self.monotonic_before + self.gap_nanos() / 2;
        ClockOffset::between(
            BoottimeNanos::from_nanos(self.boottime),
            MonotonicNanos::from_nanos(monotonic_middle),
        )
    }
}

/// Снимает `attempts` вилок через `read_bracket` и возвращает смещение самой тесной.
/// Ошибка чтения любой вилки — ошибка всего замера (молча не пропускаем).
fn tightest_bracket_offset(
    attempts: usize,
    mut read_bracket: impl FnMut() -> Result<ClockBracket, TimeReadError>,
) -> Result<ClockOffset, TimeReadError> {
    let mut tightest = read_bracket()?;
    for _ in 1..attempts {
        let candidate = read_bracket()?;
        if candidate.gap_nanos() < tightest.gap_nanos() {
            tightest = candidate;
        }
    }
    Ok(tightest.offset())
}

impl ClockOffsetSource for PortClocks {
    /// Самая тесная из [`CLOCK_BRACKET_ATTEMPTS`] вилок `MONOTONIC → BOOTTIME → MONOTONIC`,
    /// смещение — по её середине.
    fn sample_offset(&self) -> Result<ClockOffset, TimeReadError> {
        tightest_bracket_offset(CLOCK_BRACKET_ATTEMPTS, || self.read_bracket())
    }
}

/// Текущий момент НАСТОЯЩЕГО `CLOCK_MONOTONIC` — шкала показаний батареи (`BatterySample::at`) и вход `on_tick`
/// замеров тока (`power_measurement`). Батарея разряжается по настоящему времени, поэтому часы сцены здесь не
/// применяются намеренно; касания и метки приложения берутся из порта.
pub fn system_monotonic_now() -> Result<MonotonicNanos, TimeReadError> {
    SystemTimeSource.monotonic()
}

#[cfg(test)]
#[path = "clock_offset_tests.rs"]
mod tests;
