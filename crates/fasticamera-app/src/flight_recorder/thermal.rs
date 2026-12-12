//! Событие `thermal_changed{from, to}`: пишется ТОЛЬКО при смене уровня нагрева.
//!
//! `ShellEvent::ThermalStatus` приходит на каждом опросе, а не на смене. Детектор смены не заводит своего состояния:
//! предыдущее показание уже держит `ThermalPolicy` (его пишет только поток маршрутизатора), поэтому маршрутизатор
//! берёт `latest_reading()` ДО `observe(reading)` и отдаёт обе стороны сюда.
//!
//! Первое показание процесса события не даёт: «от чего менялось» неизвестно, а выдумывать `from = none` нельзя.
//! Запись, целиком снятая на одном уровне нагрева, несёт уровень в заголовке (`header.thermal_at_start`, см.
//! [`super::thermal_source`]).
//!
//! Тот же момент — показание монитора — даёт и `power_sample` (нагрев и батарея, FR24) на КАЖДОЕ показание, а не
//! на смену: его ведёт [`super::environment`]. Маршрутизатору для обоих нужен один вызов
//! [`ThermalJournal::note_reading`].

use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, EventRecord, ThermalLevel};
use shell_contract::thermal::{ThermalReading, ThermalStatus};

use super::environment::EnvironmentSampler;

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

/// Что журнал делает с каждым показанием монитора нагрева: `thermal_changed` на смену уровня и передача показания
/// выборке питания (`power_sample` на каждое). Держит маршрутизатор событий вместо голого приёмника.
#[derive(Clone, Default)]
pub struct ThermalJournal {
    sink: JournalSink,
    environment: EnvironmentSampler,
}

impl ThermalJournal {
    /// Приёмник и выборка питания одного журнала (выборку отдаёт ссылка на журнал).
    pub fn new(sink: JournalSink, environment: EnvironmentSampler) -> Self {
        Self { sink, environment }
    }

    /// Показание монитора: событие смены уровня (если сменился) и передача выборке питания. `previous` — показание
    /// ДО этого, его держит `ThermalPolicy`. Выключенный журнал не делает ничего; чтение батареи уходит на поток
    /// выборки, маршрутизатор систему не зовёт.
    pub fn note_reading(&self, previous: Option<ThermalReading>, current: &ThermalReading) {
        note_thermal_reading(&self.sink, previous, current);
        self.environment.note_thermal_reading(current);
    }
}

impl From<JournalSink> for ThermalJournal {
    /// Только приёмник, без выборки питания: тесты маршрутизатора и сценарии без оболочки.
    fn from(sink: JournalSink) -> Self {
        Self {
            sink,
            environment: EnvironmentSampler::default(),
        }
    }
}

#[cfg(test)]
#[path = "thermal_tests.rs"]
mod tests;
