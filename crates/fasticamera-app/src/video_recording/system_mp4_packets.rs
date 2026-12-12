//! Приём записей о пакетах системного MP4 от Kotlin (`ProductVideoSession`) в журнал «чёрный ящик».
//!
//! На пути системного `MediaMuxer` пакеты в файл пишет Kotlin, поэтому запись `muxer_packet` с
//! `backend = system_mp4` рождается там, а сюда приходит нативным вызовом `NativeBridge.journalMuxerPacket`
//! (экспорт — `jni_exports`, только Android; весь разбор — здесь и проверяется на ПК).
//!
//! # Таблица кодов (единая с Kotlin `MuxerPacketWire`)
//!
//! | параметр      | код | значение в журнале            |
//! |---------------|-----|-------------------------------|
//! | `track_code`  | 0   | `track = video`               |
//! |               | 1   | `track = audio`               |
//! | `outcome_code`| 0   | `outcome = written`           |
//! |               | 1   | `outcome = dropped_negative_pts` |
//!
//! Остальные параметры: `raw_pts_us` — метка как пришла от кодера (у звука — уже после вычета стартового заполнения
//! AAC); `file_pts_us` читается только при `written` (у `dropped_negative_pts` поля в записи нет);
//! `forced_step_us` — сдвиг метки при не-росте, `0` — не сдвигалась (в записи поля нет); `size_bytes` и
//! `forced_step_us` не бывают отрицательными.
//!
//! # Времена пути пакета (слой «Speed & Encoder»)
//!
//! Тот же вызов несёт числа записи `muxer_write` (замок, момент и длительность записи, «ждал старта муксера»). Rust из
//! одного вызова отдаёт запись основы `muxer_packet` БЕЗ ИЗМЕНЕНИЙ (E20) и, если слой включён и Kotlin время
//! измерил, `muxer_write`. «Не измерено» — `write_ns = ABSENT_NS` (уровень журнала `Packets`, отброшенный пакет);
//! тогда `lock_wait_ns` и `write_start_ns` обязаны быть такими же «пустыми». `lock_wait_ns` пуст и у измеренной записи,
//! если пакет ждал старта муксера в буфере (у него замок был взят раньше, чем он записан).
//!
//! Неизвестный код или недопустимое число — запись НЕ создаётся: вызов считается ([`SystemMp4PacketIntake::
//! rejected_count`]) и предупреждает в логе один раз за процесс. Домысливать запись из чужого кода нельзя:
//! ложная строка в журнале хуже пропущенной.
//!
//! # Горячий путь
//!
//! Зовётся с потоков записи Kotlin (~60 раз в секунду на видео и ~50 на звук), ВНЕ замка записи. Здесь нет замков,
//! аллокаций и паник: запись журнала — `Copy`-структура, `emit_base` кладёт её в очередь без ожидания.

use frame_journal::record::{
    BaseRecord, MuxerBackend, MuxerPacketOutcome, MuxerPacketRecord, MuxerTrack, MuxerWriteRecord, SpeedEncoderRecord,
};
use frame_journal::{JournalLayer, JournalSink};

use super::journal_wire::{ABSENT_NS, RejectLog, optional_ns, required_ns};

/// Код дорожки видео (зеркало `MuxerPacketWire.TRACK_VIDEO` в Kotlin).
pub const TRACK_CODE_VIDEO: i32 = 0;
/// Код дорожки звука (зеркало `MuxerPacketWire.TRACK_AUDIO`).
pub const TRACK_CODE_AUDIO: i32 = 1;
/// Код исхода «записан» (зеркало `MuxerPacketWire.OUTCOME_WRITTEN`).
pub const OUTCOME_CODE_WRITTEN: i32 = 0;
/// Код исхода «отброшен из-за отрицательной метки» (зеркало `MuxerPacketWire.OUTCOME_DROPPED_NEGATIVE_PTS`).
pub const OUTCOME_CODE_DROPPED_NEGATIVE_PTS: i32 = 1;

/// Числа одного вызова `NativeBridge.journalMuxerPacket` ровно в том виде, как их отдаёт Kotlin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemMp4PacketWire {
    pub track_code: i32,
    pub raw_pts_us: i64,
    pub file_pts_us: i64,
    pub size_bytes: i32,
    pub key_frame: bool,
    pub outcome_code: i32,
    pub forced_step_us: i64,
    /// Ожидание замка муксера, нс (`ABSENT_NS` — нет: время не мерялось или пакет ждал старта муксера в буфере).
    pub lock_wait_ns: i64,
    /// Начало записи сэмпла (BOOTTIME), нс (`ABSENT_NS` — не мерялось).
    pub write_start_ns: i64,
    /// Длительность записи сэмпла, нс (`ABSENT_NS` — не мерялось).
    pub write_ns: i64,
    /// Пакет ждал старта муксера в буфере и записан при старте.
    pub buffered_before_start: bool,
}

/// Почему вызов Kotlin не стал записью журнала.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketWireError {
    UnknownTrackCode(i32),
    UnknownOutcomeCode(i32),
    NegativeSize(i32),
    NegativeForcedStep(i64),
    /// Отрицательное число там, где допустимы только `0..` (или страж «нет», если поле необязательное).
    NegativeValue {
        field: &'static str,
        value: i64,
    },
    /// Часть группы времён измерена, часть нет (`write_ns` пуст, а `write_start_ns` или `lock_wait_ns` — нет).
    TimingGroupIncomplete,
    /// Времена записи пришли у пакета, который в файл не писался (отброшен): записи `muxer_write` быть не может.
    TimingOnUnwrittenPacket,
    /// Код пути записи не из таблицы (`PacketJournalBackend`).
    UnknownBackendCode(i32),
    /// Код способа записи не из таблицы (`EncoderOutputWire.WRITE_MODE_*`).
    UnknownWriteModeCode(i32),
    /// Поля очереди записи не соответствуют способу записи (в `inline` очереди нет, в `decoupled` она есть всегда).
    WriteModeFieldsMismatch,
}

impl SystemMp4PacketWire {
    /// Переводит коды Kotlin в запись журнала `muxer_packet` с `backend = system_mp4`.
    pub fn into_record(self) -> Result<MuxerPacketRecord, PacketWireError> {
        let track = match self.track_code {
            TRACK_CODE_VIDEO => MuxerTrack::Video,
            TRACK_CODE_AUDIO => MuxerTrack::Audio,
            other => return Err(PacketWireError::UnknownTrackCode(other)),
        };
        let outcome = match self.outcome_code {
            OUTCOME_CODE_WRITTEN => MuxerPacketOutcome::Written,
            OUTCOME_CODE_DROPPED_NEGATIVE_PTS => MuxerPacketOutcome::DroppedNegativePts,
            other => return Err(PacketWireError::UnknownOutcomeCode(other)),
        };
        let size_bytes = u64::try_from(self.size_bytes).map_err(|_| PacketWireError::NegativeSize(self.size_bytes))?;
        let forced_step_us =
            u64::try_from(self.forced_step_us).map_err(|_| PacketWireError::NegativeForcedStep(self.forced_step_us))?;
        // Метка в файле и сдвиг осмысленны только у записанного пакета: у отброшенного их в записи нет.
        let is_written = outcome == MuxerPacketOutcome::Written;
        Ok(MuxerPacketRecord {
            backend: MuxerBackend::SystemMp4,
            track,
            raw_pts_us: self.raw_pts_us,
            file_pts_us: is_written.then_some(self.file_pts_us),
            size_bytes,
            key_frame: self.key_frame,
            outcome,
            forced_step_us: (is_written && forced_step_us > 0).then_some(forced_step_us),
        })
    }

    /// Переводит времена вызова в запись `muxer_write`. `None` — Kotlin времени не мерил.
    pub fn into_write_record(self) -> Result<Option<MuxerWriteRecord>, PacketWireError> {
        let track = match self.track_code {
            TRACK_CODE_VIDEO => MuxerTrack::Video,
            TRACK_CODE_AUDIO => MuxerTrack::Audio,
            other => return Err(PacketWireError::UnknownTrackCode(other)),
        };
        if self.write_ns == ABSENT_NS {
            // Не мерялось: остальные времена тоже обязаны быть «пустыми», иначе вызов собран с ошибкой.
            return if self.write_start_ns == ABSENT_NS && self.lock_wait_ns == ABSENT_NS {
                Ok(None)
            } else {
                Err(PacketWireError::TimingGroupIncomplete)
            };
        }
        if self.outcome_code != OUTCOME_CODE_WRITTEN {
            return Err(PacketWireError::TimingOnUnwrittenPacket);
        }
        let write_ns = required_ns("write_ns", self.write_ns)?;
        let write_start_ns = required_ns("write_start_ns", self.write_start_ns)?;
        Ok(Some(MuxerWriteRecord {
            backend: MuxerBackend::SystemMp4,
            track,
            raw_pts_us: self.raw_pts_us,
            lock_wait_ns: optional_ns("lock_wait_ns", self.lock_wait_ns)?,
            // BOOTTIME в `i64` помещается с запасом на века (проверено `required_ns`: не отрицательно).
            write_start_ns: i64::try_from(write_start_ns).unwrap_or(i64::MAX),
            write_ns,
            buffered_before_start: self.buffered_before_start,
        }))
    }
}

/// Приёмник вызовов Kotlin: переводит их в записи журнала и считает отвергнутые.
#[derive(Debug, Default)]
pub struct SystemMp4PacketIntake {
    /// Вызовы, отвергнутые из-за неизвестного кода или недопустимого числа.
    rejects: RejectLog,
}

impl SystemMp4PacketIntake {
    pub const fn new() -> Self {
        Self {
            rejects: RejectLog::new(),
        }
    }

    /// Отдаёт пакет в журнал. Журнал выключен — ничего не делает и ничего не считает (E10: поведение от журнала
    /// не зависит). Отвергнутый вызов считается и один раз попадает в лог.
    ///
    /// Запись основы `muxer_packet` не зависит от слоя; `muxer_write` отдаётся только при включённом слое «Speed &
    /// Encoder» (при выключенном числа времени даже не разбираются).
    pub fn deliver(&self, sink: &JournalSink, wire: SystemMp4PacketWire) {
        if !sink.is_base_active() {
            return;
        }
        match wire.into_record() {
            Ok(record) => sink.emit_base(|| BaseRecord::MuxerPacket(record)),
            Err(error) => {
                self.rejects.note("journalMuxerPacket", &error);
                return;
            }
        }
        if !sink.is_layer_active(JournalLayer::SpeedEncoder) {
            return;
        }
        match wire.into_write_record() {
            Ok(Some(record)) => sink.emit_speed_encoder(|| SpeedEncoderRecord::MuxerWrite(record)),
            Ok(None) => {}
            Err(error) => self.rejects.note("journalMuxerPacket", &error),
        }
    }

    /// Сколько вызовов Kotlin отвергнуто (их записей в журнале нет).
    pub fn rejected_count(&self) -> u64 {
        self.rejects.count()
    }
}

/// Приёмник процесса: его зовёт JNI-экспорт.
pub fn process_intake() -> &'static SystemMp4PacketIntake {
    static INTAKE: SystemMp4PacketIntake = SystemMp4PacketIntake::new();
    &INTAKE
}

#[cfg(test)]
#[path = "system_mp4_packets_tests.rs"]
mod tests;
