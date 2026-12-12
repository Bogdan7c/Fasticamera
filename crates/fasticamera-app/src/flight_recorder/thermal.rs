//! Событие `thermal_changed{from, to}`: пишется ТОЛЬКО при смене уровня нагрева.
//!
//! `ShellEvent::ThermalStatus` приходит на каждом опросе, а не на смене. Детектор смены не заводит своего состояния:
//! предыдущее показание уже держит `ThermalPolicy` (его пишет только поток маршрутизатора), поэтому маршрутизатор
//! берёт `latest_reading()` ДО `observe(reading)` и отдаёт обе стороны сюда.
//!
//! Первое показание процесса события не даёт: «от чего менялось» неизвестно, а выдумывать `from = none` нельзя.
//! Запись, целиком снятая на одном уровне нагрева, несёт уровень в заголовке (`header.thermal_at_start`, см.
//! [`super::thermal_source`]).

use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, EventRecord, ThermalLevel};
use shell_contract::thermal::{ThermalReading, ThermalStatus};

/// Уровень журнала по статусу Android (шкалы совпадают по именам и порядку).
pub fn thermal_level_of(status: ThermalStatus) -> ThermalLevel {
    match status {
        ThermalStatus::None => ThermalLevel::None,
        ThermalStatus::Light => ThermalLevel::Light,
        ThermalStatus::Moderate => ThermalLevel::Moderate,
        ThermalStatus::Severe => ThermalLevel::Severe,
        ThermalStatus::Critical => ThermalLevel::Critical,
        ThermalStatus::Emergency => ThermalLevel::Emergency,
        ThermalStatus::Shutdown => ThermalLevel::Shutdown,
    }
}

/// Событие смены уровня; `None` — показаний раньше не было или уровень тот же.
pub fn thermal_change(previous: Option<ThermalStatus>, current: ThermalStatus) -> Option<EventRecord> {
    let from = previous?;
    (from != current).then(|| EventRecord::ThermalChanged {
        from: thermal_level_of(from),
        to: thermal_level_of(current),
    })
}

/// Отдаёт `thermal_changed` приёмнику, если уровень сменился. Выключенный журнал ничего не вычисляет.
pub fn note_thermal_reading(sink: &JournalSink, previous: Option<ThermalReading>, current: &ThermalReading) {
    let Some(event) = thermal_change(previous.map(|reading| reading.status), current.status) else {
        return;
    };
    sink.emit_base(|| BaseRecord::Event(event));
}

#[cfg(test)]
#[path = "thermal_tests.rs"]
mod tests;
