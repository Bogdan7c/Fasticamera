//! Учёт записанного за запись: строки по видам, события по именам, потерянные записи.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::record::QueuedRecord;

/// Счётчики одной записи (журнала одного видеофайла).
#[derive(Debug, Default)]
pub(crate) struct RecordingCounters {
    counts: BTreeMap<&'static str, u64>,
    events: BTreeMap<&'static str, u64>,
    records_lost: u64,
    records_written: u64,
}

impl RecordingCounters {
    /// Запись ушла в файл строкой.
    pub(crate) fn note_written(&mut self, record: &QueuedRecord) {
        *self.counts.entry(record.kind_name()).or_default() += 1;
        if let Some(event_name) = record.event_name() {
            *self.events.entry(event_name).or_default() += 1;
        }
        self.records_written += 1;
    }

    /// Записи потеряны (очередь, предыстория, сбой записи на диск).
    pub(crate) fn note_lost(&mut self, count: u64) {
        self.records_lost = self.records_lost.saturating_add(count);
    }

    /// Записи, уже учтённые как записанные, пропали вместе с буфером при сбое записи на диск.
    pub(crate) fn revoke_written(&mut self, count: u64) {
        self.records_written = self.records_written.saturating_sub(count);
        self.note_lost(count);
    }

    pub(crate) fn records_lost(&self) -> u64 {
        self.records_lost
    }

    pub(crate) fn records_written(&self) -> u64 {
        self.records_written
    }

    /// Итог для строки `footer`.
    pub(crate) fn footer(&self, ended_ns: u64) -> Footer<'_> {
        Footer {
            k: "footer",
            ended_ns,
            counts: &self.counts,
            events: &self.events,
            records_lost: self.records_lost,
        }
    }
}

/// Строка итога (`k = "footer"`): её наличие отличает штатно закрытый журнал от оборванного.
#[derive(Debug, Serialize)]
pub(crate) struct Footer<'a> {
    k: &'static str,
    ended_ns: u64,
    counts: &'a BTreeMap<&'static str, u64>,
    events: &'a BTreeMap<&'static str, u64>,
    records_lost: u64,
}
