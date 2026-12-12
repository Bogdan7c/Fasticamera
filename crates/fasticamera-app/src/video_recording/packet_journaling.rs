//! Решение «что писать в журнал о пакетах файла» на старте записи (E25): уровень для платформенной сессии кодера.
//!
//! Решение принимает приложение, платформа его только исполняет. Уровень фиксируется на всю запись (набор слоёв
//! журнала не меняется, пока запись идёт), поэтому порт спрашивает его один раз при открытии кодера:
//! * журнал записи не открыт → [`PacketJournaling::Off`] (Kotlin не делает ни одного вызова ради журнала);
//! * открыт, слой «Speed & Encoder» выключен → [`PacketJournaling::Packets`] (только `muxer_packet`);
//! * открыт, слой включён → [`PacketJournaling::PacketsAndTiming`] (ещё `encoder_output` и `muxer_write`).

use frame_journal::record::MuxerBackend;
use shell_contract::video_recorder::{PacketJournalBackend, PacketJournaling};

use crate::flight_recorder::RecordingJournal;

/// Уровень журнала пакетов для записи, которая открывается СЕЙЧАС, файлом пути `backend`.
pub(super) fn packet_journaling_level(journal: &RecordingJournal, backend: MuxerBackend) -> PacketJournaling {
    if !journal.packets_enabled() {
        PacketJournaling::Off
    } else if journal.packet_journal(backend).timing_enabled() {
        PacketJournaling::PacketsAndTiming
    } else {
        PacketJournaling::Packets
    }
}

/// Подпись пути записи для платформенной стороны (`shell-contract` от журнала не зависит).
pub(super) fn platform_backend(backend: MuxerBackend) -> PacketJournalBackend {
    match backend {
        MuxerBackend::SystemMp4 => PacketJournalBackend::SystemMp4,
        MuxerBackend::RustMov => PacketJournalBackend::RustMov,
        MuxerBackend::RustMp4 => PacketJournalBackend::RustMp4,
    }
}

#[cfg(test)]
#[path = "packet_journaling_tests.rs"]
mod tests;
