//! Запись `muxer_packet` для пути записи файла Rust-муксером (`fasticamera-video-mux`): одна запись на КАЖДЫЙ
//! пакет, лёгший в контейнер (видео и звук).
//!
//! Связь «время в файле ↔ пакет кодера» пишется явно (E2): `raw_pts_us` — как пакет пришёл от кодера,
//! `file_pts_us` — что легло в контейнер, `forced_step_us` — на сколько метка сдвинута ради строгого роста.
//! Арифметикой (начало отсчёта, пауза, округление до мкс) связь не восстанавливается.
//!
//! Слой «Speed & Encoder» добавляет к каждому записанному пакету запись `muxer_write` (когда и сколько писали сэмпл
//! в файл). Время начала берёт [`WriteTimer`]: при выключенном слое он не читает часы вовсе (E13). Запись `muxer_packet`
//! от слоя не зависит и не меняется (E20).
//!
//! Тип дёшево клонируется и безопасен для потока муксера: внутри приёмник журнала (атомарная проверка флага и
//! `try_send`), замков и ожиданий нет.

use std::time::Instant;

use frame_journal::record::{
    BaseRecord, EventRecord, MuxerBackend, MuxerPacketOutcome, MuxerPacketRecord, MuxerTrack, MuxerWriteRecord,
    SpeedEncoderRecord, StaticLabel,
};
use frame_journal::{JournalClock, JournalLayer, JournalSink};

use super::journal_time::JournalTime;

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

/// Как пакет дошёл до записи в файл: сразу или ждал, пока муксер получит первый видеопакет (ноль файла).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketArrival {
    /// Записан, как только пришёл.
    Live,
    /// Копился в буфере до первого видеопакета и записан при старте файла (`buffered_before_start` в журнале).
    BufferedBeforeStart,
}

/// Секундомер записи одного сэмпла в файл: берётся ДО записи, закрывается в [`MuxPacketJournal::written`].
/// Слой выключен — секундомер пустой и часов не читает.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteTimer {
    /// Начало записи; `None` — слой выключен, время не меряется.
    started: Option<WriteStart>,
}

/// Начало записи сэмпла двумя чтениями разного смысла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WriteStart {
    /// МЕТКА записи журнала (`write_start_ns`): шкала меток службы, та же, что у кадров.
    mark_boottime_ns: u64,
    /// ЗАМЕР цены записи на диск (`write_ns`): настоящие часы — при остановленных часах приложения диск пишет
    /// столько же.
    since: Instant,
}

/// Журнал пакетов одной сессии записи файла. Пустышка, если журнал записи не открыт.
#[derive(Clone)]
pub struct MuxPacketJournal {
    sink: JournalSink,
    backend: MuxerBackend,
    /// Часы меток службы журнала.
    time: JournalTime,
}

impl MuxPacketJournal {
    pub fn new(sink: JournalSink, backend: MuxerBackend, time: JournalTime) -> Self {
        Self { sink, backend, time }
    }

    /// Журнала пакетов нет (умолчание сценариев и тестов).
    pub fn disabled() -> Self {
        Self {
            sink: JournalSink::disabled(),
            backend: MuxerBackend::RustMov,
            // Пустышка часов не читает: привязывать нечего.
            time: JournalTime::default(),
        }
    }

    /// Включён ли слой «Speed & Encoder» для этой записи: стоит ли Kotlin и потоку записи мерить время пути пакета.
    /// Набор слоёв фиксируется на старте записи, поэтому ответ не меняется до её конца.
    pub fn timing_enabled(&self) -> bool {
        self.sink.is_layer_active(JournalLayer::SpeedEncoder)
    }

    /// Запускает секундомер записи сэмпла. Звать прямо перед записью в муксер.
    pub fn start_write_timer(&self) -> WriteTimer {
        WriteTimer {
            started: self.timing_enabled().then(|| WriteStart {
                mark_boottime_ns: self.time.boottime_ns(),
                since: Instant::now(),
            }),
        }
    }

    /// Пакет записан в файл: запись `muxer_packet` (основа, не меняется) и, если секундомер шёл, `muxer_write`.
    pub fn written(&self, packet: WrittenPacket, timer: WriteTimer, arrival: PacketArrival) {
        // Часы читаем до отдачи записей: их постановка в очередь в длительность записи не входит.
        if let Some(start) = timer.started {
            let write_ns = u64::try_from(start.since.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.sink.emit_speed_encoder(|| {
                SpeedEncoderRecord::MuxerWrite(MuxerWriteRecord {
                    backend: self.backend,
                    track: packet.track,
                    raw_pts_us: packet.raw_pts_us,
                    // Замка муксера у Rust-пути нет: пишет один поток `fasticamera-video-mux`.
                    lock_wait_ns: None,
                    write_start_ns: i64::try_from(start.mark_boottime_ns).unwrap_or(i64::MAX),
                    write_ns,
                    buffered_before_start: arrival == PacketArrival::BufferedBeforeStart,
                })
            });
        }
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
