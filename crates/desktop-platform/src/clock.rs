//! Шкала касаний и тиков (`CLOCK_MONOTONIC`) настольной сборки — из общего порта часов приложения.
//!
//! Своих часов у платформы ПК нет: все времена шва (касания, клавиши, тики vsync, `t_ns` журнала) берутся из того
//! же [`SharedTimeSource`], что получают движок, рендер и запись (`PlatformParts::time`). Без источника кадров это
//! настоящие часы, с проигрывателем сцены — часы сцены: на паузе и заморозке касания и такт идут в одном времени с
//! приложением.

use std::sync::atomic::{AtomicI64, Ordering};

use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::SharedTimeSource;

/// Читатель шкалы `MONOTONIC` порта, который никогда не отдаёт время назад.
///
/// Отказ чтения (с верными аргументами ядро его не допускает) не прячется: он пишется в журнал процесса, а время
/// берётся последним прочитанным — такт и касания не прыгают в прошлое.
#[derive(Debug)]
pub struct MonotonicReader {
    time: SharedTimeSource,
    /// Последнее отданное значение, нс.
    last_nanos: AtomicI64,
}

impl MonotonicReader {
    pub fn new(time: SharedTimeSource) -> Self {
        Self {
            time,
            last_nanos: AtomicI64::new(0),
        }
    }

    /// Часы, по которым идёт этот читатель.
    pub fn time(&self) -> &SharedTimeSource {
        &self.time
    }

    /// Текущий момент.
    pub fn now(&self) -> MonotonicNanos {
        match self.time.monotonic() {
            Ok(now) => {
                self.last_nanos.fetch_max(now.as_nanos(), Ordering::AcqRel);
                now
            }
            Err(error) => {
                tracing::error!(target: "desktop_platform::clock", %error, "часы приложения не прочитались");
                MonotonicNanos::from_nanos(self.last_nanos.load(Ordering::Acquire))
            }
        }
    }
}
