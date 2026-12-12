//! Запись `muxer_packet` для пути записи файла Rust-муксером (`fasticamera-video-mux`): одна запись на КАЖДЫЙ
//! пакет, лёгший в контейнер (видео и звук).
//!
//! Связь «время в файле ↔ пакет кодера» пишется явно (E2): `raw_pts_us` — как пакет пришёл от кодера,
//! `file_pts_us` — что легло в контейнер, `forced_step_us` — на сколько метка сдвинута ради строгого роста.
//! Арифметикой (начало отсчёта, пауза, округление до мкс) связь не восстанавливается.
//!
//! Тип дёшево клонируется и безопасен для потока муксера: внутри приёмник журнала (атомарная проверка флага и
//! `try_send`), замков и ожиданий нет.

use frame_journal::JournalSink;
use frame_journal::record::{
    BaseRecord, EventRecord, MuxerBackend, MuxerPacketOutcome, MuxerPacketRecord, MuxerTrack, StaticLabel,
};

/// Что известно о пакете, который муксер положил в файл (или отбросил).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrittenPacket {
    pub track: MuxerTrack,
    /// Метка пакета от кодера/звукового тракта, мкс.
    pub raw_pts_us: i64,
    /// Метка в контейнере, мкс.
    pub file_pts_us: i64,
    /// На сколько мкс метка сдвинута ради строгого роста (`None` — не сдвигалась); считает [`forced_step_us`] тот,
    /// кто знает «естественную» метку пакета.
    pub forced_step_us: Option<u64>,
    /// Размер сэмпла в файле, байт (для видео — после перевода Annex-B в длины, его возвращает муксер).
    pub size_bytes: usize,
    pub key_frame: bool,
}

/// Журнал пакетов одной сессии записи файла. Пустышка, если журнал записи не открыт.
#[derive(Clone)]
pub struct MuxPacketJournal {
    sink: JournalSink,
    backend: MuxerBackend,
}

impl MuxPacketJournal {
    pub fn new(sink: JournalSink, backend: MuxerBackend) -> Self {
        Self { sink, backend }
    }

    /// Журнала пакетов нет (умолчание сценариев и тестов).
    pub fn disabled() -> Self {
        Self {
            sink: JournalSink::disabled(),
            backend: MuxerBackend::RustMov,
        }
    }

    /// Пакет записан в файл.
    pub fn written(&self, packet: WrittenPacket) {
        self.sink.emit_base(|| {
            BaseRecord::MuxerPacket(MuxerPacketRecord {
                backend: self.backend,
                track: packet.track,
                raw_pts_us: packet.raw_pts_us,
                file_pts_us: Some(packet.file_pts_us),
                size_bytes: packet.size_bytes as u64,
                key_frame: packet.key_frame,
                outcome: MuxerPacketOutcome::Written,
                forced_step_us: packet.forced_step_us,
            })
        });
    }

    /// Муксер отказал: файл не пишется дальше (`muxer_failure`). `reason` — метка владельца сбоя, не текст ошибки.
    pub fn muxer_failure(&self, reason: StaticLabel) {
        self.sink
            .emit_base(|| BaseRecord::Event(EventRecord::MuxerFailure { reason: Some(reason) }));
    }

    /// Пакет отброшен: его метка раньше начала файла, в контейнер он не лёг.
    pub fn dropped_negative_pts(&self, track: MuxerTrack, raw_pts_us: i64, size_bytes: usize) {
        self.sink.emit_base(|| {
            BaseRecord::MuxerPacket(MuxerPacketRecord {
                backend: self.backend,
                track,
                raw_pts_us,
                file_pts_us: None,
                size_bytes: size_bytes as u64,
                key_frame: false,
                outcome: MuxerPacketOutcome::DroppedNegativePts,
                forced_step_us: None,
            })
        });
    }
}

/// На сколько мкс метка файла больше «естественной» метки пакета. `None` — сдвига не было.
///
/// «Естественная» метка — та, что получилась бы без требования строгого роста: для видео `raw − origin` (не меньше
/// нуля), для звука — метка после выравнивания по нулю файла. Сдвиг делает `VideoSampleClock` (и звуковой тракт),
/// когда метка не выросла: тогда он кладёт «предыдущая + шаг».
pub fn forced_step_us(natural_us: i64, file_pts_us: i64) -> Option<u64> {
    u64::try_from(file_pts_us - natural_us).ok().filter(|step| *step > 0)
}

#[cfg(test)]
#[path = "mux_packets_tests.rs"]
mod tests;
