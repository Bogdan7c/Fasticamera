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
//! Неизвестный код или недопустимое число — запись НЕ создаётся: вызов считается ([`SystemMp4PacketIntake::
//! rejected_count`]) и предупреждает в логе один раз за процесс. Домысливать запись из чужого кода нельзя:
//! ложная строка в журнале хуже пропущенной.
//!
//! # Горячий путь
//!
//! Зовётся с потоков записи Kotlin (~60 раз в секунду на видео и ~50 на звук), ВНЕ замка записи. Здесь нет замков,
//! аллокаций и паник: запись журнала — `Copy`-структура, `emit_base` кладёт её в очередь без ожидания.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, MuxerBackend, MuxerPacketOutcome, MuxerPacketRecord, MuxerTrack};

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
}

/// Почему вызов Kotlin не стал записью журнала.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketWireError {
    UnknownTrackCode(i32),
    UnknownOutcomeCode(i32),
    NegativeSize(i32),
    NegativeForcedStep(i64),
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
}

/// Приёмник вызовов Kotlin: переводит их в записи журнала и считает отвергнутые.
#[derive(Debug, Default)]
pub struct SystemMp4PacketIntake {
    /// Сколько вызовов отвергнуто из-за неизвестного кода или недопустимого числа.
    rejected: AtomicU64,
    /// Предупреждение в лог уже было (оно одно за процесс: вызовов десятки в секунду).
    warned: AtomicBool,
}

impl SystemMp4PacketIntake {
    pub const fn new() -> Self {
        Self {
            rejected: AtomicU64::new(0),
            warned: AtomicBool::new(false),
        }
    }

    /// Отдаёт пакет в журнал. Журнал выключен — ничего не делает и ничего не считает (E10: поведение от журнала
    /// не зависит). Отвергнутый вызов считается и один раз попадает в лог.
    pub fn deliver(&self, sink: &JournalSink, wire: SystemMp4PacketWire) {
        if !sink.is_base_active() {
            return;
        }
        match wire.into_record() {
            Ok(record) => sink.emit_base(|| BaseRecord::MuxerPacket(record)),
            Err(error) => self.reject(error),
        }
    }

    /// Сколько вызовов Kotlin отвергнуто (их записей в журнале нет).
    pub fn rejected_count(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    fn reject(&self, error: PacketWireError) {
        self.rejected.fetch_add(1, Ordering::Relaxed);
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                target: "fasticamera::flight_recorder",
                ?error,
                "Kotlin отдал журналу пакет с неизвестным кодом или недопустимым числом: записи нет (дальше только счётчик)"
            );
        }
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
