//! Состояние раздачи в журнале «чёрный ящик» (событие `lan_share`, sim-04b).
//!
//! Раздача по Wi-Fi занимает процессор, сеть и накопитель в то же время, когда идёт съёмка. Без строки в журнале
//! просадку видео в такой момент нельзя объяснить: журнал видел бы просадку, но не её виновника.
//!
//! # Правила
//! * пишем на смену фазы или числа соединений; рост счётчика байт сменой не считается (иначе журнал заполнился бы
//!   строкой на каждый шаг передачи);
//! * файл журнала начинается с предыстории в пару секунд, поэтому состояние, которое пишется только при изменении,
//!   может остаться за его пределами. Продюсер сам повторяет текущее состояние на первом кадре каждого НОВОГО файла
//!   (номер файла ведёт [`JournalSink::file_epoch`]), как это делают запросы экспозиции (FR36);
//! * журнал выключен — ничего не читаем и не собираем: ни замков владельца, ни записей;
//! * состояние пишем и когда раздача выключена: «раздача выключена на этой записи» и «раздачу не снимали» — разные
//!   факты для разбора просадки.

use frame_journal::record::{BaseRecord, EventRecord, LanSharePhase};
use frame_journal::{JournalFileEpoch, JournalSink};

use super::handle::SceneSharingHandle;
use super::telemetry::{SharingPhase, SharingTelemetry};

/// Что и для какого файла журнала уже записано.
#[derive(Debug, Clone, Copy)]
struct Written {
    /// Файл журнала, для которого записано состояние.
    epoch: JournalFileEpoch,
    /// Записанное состояние (по нему видно, что фаза или число соединений сменились).
    telemetry: SharingTelemetry,
}

/// Писатель состояния раздачи в журнал. Один на экран; зовётся раз за кадр.
pub struct SharingJournalFeed {
    sink: JournalSink,
    written: Option<Written>,
}

impl SharingJournalFeed {
    /// Писатель в приёмник `sink`; приёмник-пустышка делает его бездействующим.
    pub fn new(sink: JournalSink) -> Self {
        Self { sink, written: None }
    }

    /// Записывает состояние, если оно сменилось или начался новый файл журнала. Возвращает, была ли запись.
    pub fn poll(&mut self, handle: &SceneSharingHandle) -> bool {
        if !self.sink.is_base_active() {
            // Журнал выключен: память стёрта, чтобы при включении состояние записалось в первый же файл.
            self.written = None;
            return false;
        }
        // Номер файла читается один раз: файл, открывшийся между чтением и записью, вызовет повтор на следующем кадре.
        let epoch = self.sink.file_epoch();
        let telemetry = handle.telemetry();
        if !self.is_owed(epoch, &telemetry) {
            return false;
        }
        let phase = journal_phase(telemetry.phase);
        let connections = u32::try_from(telemetry.connections).unwrap_or(u32::MAX);
        let bytes_sent = telemetry.bytes_sent;
        self.sink
            .emit_base(|| BaseRecord::Event(EventRecord::lan_share(phase, connections, bytes_sent)));
        self.written = Some(Written { epoch, telemetry });
        true
    }

    /// Нужна ли запись: ничего не писали, начался новый файл или сменились фаза/число соединений.
    fn is_owed(&self, epoch: JournalFileEpoch, telemetry: &SharingTelemetry) -> bool {
        match &self.written {
            None => true,
            Some(written) => written.epoch != epoch || written.telemetry.differs_for_journal(telemetry),
        }
    }
}

/// Слово фазы владельца → слово словаря журнала.
fn journal_phase(phase: SharingPhase) -> LanSharePhase {
    match phase {
        SharingPhase::Off => LanSharePhase::Off,
        SharingPhase::Serving => LanSharePhase::Serving,
        SharingPhase::WaitingForRecording => LanSharePhase::WaitingForRecording,
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
