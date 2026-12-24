//! Приём записей `encoder_output` от Kotlin (слив кодера) в журнал «чёрный ящик» (слой «Speed & Encoder»).
//!
//! Запись «пакет выдан кодером» рождается на потоке слива Kotlin ПОСЛЕ `releaseOutputBuffer` (системный MP4 —
//! `ProductVideoSession`, свой муксер — `MovVideoEncoderSession`) и приходит сюда нативным вызовом
//! `NativeBridge.journalEncoderOutput` (экспорт — `jni_exports`, только Android; весь разбор — здесь и проверяется на ПК).
//!
//! # Таблица кодов (единая с Kotlin `EncoderOutputWire`)
//!
//! | параметр          | код | значение в журнале                         |
//! |-------------------|-----|--------------------------------------------|
//! | `backend_code`    | 0/1/2 | `system_mp4` / `rust_mov` / `rust_mp4` (`shell_contract::PacketJournalBackend`) |
//! | `write_mode_code` | 0   | `write_mode = inline`                      |
//! |                   | 1   | `write_mode = decoupled`                   |
//!
//! Необязательные числа (`dequeue_wait_ns`, `handoff_wait_ns`, `queue_depth`) — страж «нет» из
//! [`super::journal_wire`]. Способ записи задаёт, какие поля очереди обязательны: в `inline` очереди записи нет
//! (оба поля «нет»), в `decoupled` она есть всегда (оба поля есть, `0` — настоящее значение). Несоответствие — ошибка
//! вызова, а не молчаливая подгонка.
//!
//! Неизвестный код или недопустимое число — запись НЕ создаётся: вызов считается и один раз предупреждает в логе.
//!
//! # Горячий путь
//!
//! Зовётся с потока слива Kotlin ~60 раз в секунду, ВНЕ любых замков: без аллокаций и паник. Слой выключен — разбор
//! не выполняется вовсе (Kotlin при этом и не зовёт: уровень `Packets` не мерит времена).

use frame_journal::record::{
    EncoderDrainTimings, EncoderOutputRecord, EncoderWriteMode, MuxerBackend, SpeedEncoderRecord,
};
use frame_journal::{JournalLayer, JournalSink};
use shell_contract::video_recorder::PacketJournalBackend;

use super::journal_wire::{RejectLog, optional_count, optional_ns, required_ns};
use super::system_mp4_packets::PacketWireError;

/// Код способа записи «слив пишет сам» (зеркало `EncoderOutputWire.WRITE_MODE_INLINE`).
pub const WRITE_MODE_CODE_INLINE: i32 = 0;
/// Код способа записи «через очередь, пишет отдельный поток» (зеркало `EncoderOutputWire.WRITE_MODE_DECOUPLED`).
pub const WRITE_MODE_CODE_DECOUPLED: i32 = 1;

/// Числа одного вызова `NativeBridge.journalEncoderOutput` ровно в том виде, как их отдаёт Kotlin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderOutputWire {
    pub backend_code: i32,
    pub write_mode_code: i32,
    pub raw_pts_us: i64,
    pub dequeued_ns: i64,
    pub dequeue_wait_ns: i64,
    pub busy_ns: i64,
    pub release_ns: i64,
    pub handoff_wait_ns: i64,
    pub queue_depth: i32,
}

impl EncoderOutputWire {
    /// Переводит коды и стражи Kotlin в запись журнала `encoder_output`.
    pub fn into_record(self) -> Result<EncoderOutputRecord, PacketWireError> {
        let backend = match PacketJournalBackend::from_wire_code(self.backend_code) {
            Some(PacketJournalBackend::SystemMp4) => MuxerBackend::SystemMp4,
            Some(PacketJournalBackend::RustMov) => MuxerBackend::RustMov,
            Some(PacketJournalBackend::RustMp4) => MuxerBackend::RustMp4,
            None => return Err(PacketWireError::UnknownBackendCode(self.backend_code)),
        };
        let write_mode = match self.write_mode_code {
            WRITE_MODE_CODE_INLINE => EncoderWriteMode::Inline,
            WRITE_MODE_CODE_DECOUPLED => EncoderWriteMode::Decoupled,
            other => return Err(PacketWireError::UnknownWriteModeCode(other)),
        };
        let handoff_wait_ns = optional_ns("handoff_wait_ns", self.handoff_wait_ns)?;
        let queue_depth = optional_count("queue_depth", self.queue_depth)?;
        let queue_fields_present = handoff_wait_ns.is_some() && queue_depth.is_some();
        let queue_fields_absent = handoff_wait_ns.is_none() && queue_depth.is_none();
        let consistent = match write_mode {
            EncoderWriteMode::Inline => queue_fields_absent,
            EncoderWriteMode::Decoupled => queue_fields_present,
        };
        if !consistent {
            return Err(PacketWireError::WriteModeFieldsMismatch);
        }
        Ok(EncoderOutputRecord {
            backend,
            write_mode,
            raw_pts_us: self.raw_pts_us,
            dequeued_ns: self.dequeued_ns,
            dequeue_wait_ns: optional_ns("dequeue_wait_ns", self.dequeue_wait_ns)?,
            drain: Some(EncoderDrainTimings {
                busy_ns: required_ns("busy_ns", self.busy_ns)?,
                release_ns: required_ns("release_ns", self.release_ns)?,
            }),
            handoff_wait_ns,
            queue_depth,
        })
    }
}

/// Приёмник вызовов Kotlin: переводит их в записи журнала и считает отвергнутые.
#[derive(Debug, Default)]
pub struct EncoderOutputIntake {
    rejects: RejectLog,
}

impl EncoderOutputIntake {
    pub const fn new() -> Self {
        Self {
            rejects: RejectLog::new(),
        }
    }

    /// Отдаёт пакет в журнал. Слой «Speed & Encoder» (или журнал) выключен — ничего не разбирает и не считает (E10, E13).
    pub fn deliver(&self, sink: &JournalSink, wire: EncoderOutputWire) {
        if !sink.is_layer_active(JournalLayer::SpeedEncoder) {
            return;
        }
        match wire.into_record() {
            Ok(record) => sink.emit_speed_encoder(|| SpeedEncoderRecord::EncoderOutput(record)),
            Err(error) => self.rejects.note("journalEncoderOutput", &error),
        }
    }

    /// Сколько вызовов Kotlin отвергнуто (их записей в журнале нет).
    pub fn rejected_count(&self) -> u64 {
        self.rejects.count()
    }
}

/// Приёмник процесса: его зовёт JNI-экспорт.
pub fn process_encoder_output_intake() -> &'static EncoderOutputIntake {
    static INTAKE: EncoderOutputIntake = EncoderOutputIntake::new();
    &INTAKE
}

#[cfg(test)]
#[path = "encoder_output_packets_tests.rs"]
mod tests;
