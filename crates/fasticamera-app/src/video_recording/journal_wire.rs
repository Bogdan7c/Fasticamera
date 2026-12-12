//! Общее для приёма записей журнала от Kotlin ([`super::system_mp4_packets`], [`super::encoder_output_packets`]):
//! стражи «значения нет» на проводе и счёт отвергнутых вызовов.
//!
//! # Стражи (единые с Kotlin `MuxerPacketWire.ABSENT_NS` и `MuxerPacketWire.ABSENT_COUNT`)
//!
//! На JNI нельзя передать `Option`, а `0` — настоящее значение (ожидания не было, очередь пуста). Поэтому «значения
//! нет» — отрицательная константа; любое ДРУГОЕ отрицательное число — ошибка вызова, а не «нет».

use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::system_mp4_packets::PacketWireError;

/// «Длительности или момента нет» (зеркало `MuxerPacketWire.ABSENT_NS`).
pub const ABSENT_NS: i64 = -1;
/// «Числа нет» у счётчика (зеркало `MuxerPacketWire.ABSENT_COUNT`).
pub const ABSENT_COUNT: i32 = -1;

/// Необязательная длительность или момент: [`ABSENT_NS`] → `None`, неотрицательное → `Some`, прочее — ошибка.
pub(super) fn optional_ns(field: &'static str, raw: i64) -> Result<Option<u64>, PacketWireError> {
    if raw == ABSENT_NS {
        return Ok(None);
    }
    required_ns(field, raw).map(Some)
}

/// Обязательная длительность или момент: отрицательное (в том числе страж) — ошибка.
pub(super) fn required_ns(field: &'static str, raw: i64) -> Result<u64, PacketWireError> {
    u64::try_from(raw).map_err(|_| PacketWireError::NegativeValue { field, value: raw })
}

/// Необязательный счётчик: [`ABSENT_COUNT`] → `None`, неотрицательное → `Some`, прочее — ошибка.
pub(super) fn optional_count(field: &'static str, raw: i32) -> Result<Option<u32>, PacketWireError> {
    if raw == ABSENT_COUNT {
        return Ok(None);
    }
    u32::try_from(raw)
        .map(Some)
        .map_err(|_| PacketWireError::NegativeValue {
            field,
            value: i64::from(raw),
        })
}

/// Счёт вызовов Kotlin, не ставших записью журнала. Предупреждение в лог — одно за процесс на приёмник: вызовов десятки
/// в секунду, а причина у всех одна.
#[derive(Debug, Default)]
pub struct RejectLog {
    rejected: AtomicU64,
    warned: AtomicBool,
}

impl RejectLog {
    pub const fn new() -> Self {
        Self {
            rejected: AtomicU64::new(0),
            warned: AtomicBool::new(false),
        }
    }

    /// Сколько вызовов отвергнуто.
    pub fn count(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Считает отвергнутый вызов `call` и в первый раз предупреждает в логе.
    pub fn note(&self, call: &'static str, error: &dyn Debug) {
        self.rejected.fetch_add(1, Ordering::Relaxed);
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                target: "fasticamera::flight_recorder",
                call,
                ?error,
                "Kotlin отдал журналу вызов с неизвестным кодом или недопустимым числом: записи нет (дальше только счётчик)"
            );
        }
    }
}
