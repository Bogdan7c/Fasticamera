//! Запись видеопакета, лёгшего в файл Rust-муксера, в журнал «чёрный ящик» (`muxer_packet` и, если слой
//! «Speed & Encoder» включён, `muxer_write`).
//!
//! Вынесено из `mov_session.rs` (файл у предела размера): там остаётся один вызов вместо блока из полей записи.

use frame_journal::record::MuxerTrack;
use shell_contract::video_recorder::VideoEncodedPacket;

use crate::flight_recorder::mux_packets::{PacketArrival, WriteTimer};
use crate::flight_recorder::{MuxPacketJournal, WrittenPacket, forced_step_us};

/// Где в файле оказался видеопакет, записанный муксером: числа, которых нет в самом пакете кодера.
pub(super) struct VideoPlacement {
    /// Метка первого видеопакета записи: «ноль» файла (мкс).
    pub origin_us: i64,
    /// Метка в файле после требования строгого роста (мкс).
    pub file_pts_us: i64,
    /// Размер сэмпла в ФАЙЛЕ, а не пакета кодера: муксер переводит стартовые коды Annex-B в длины, и при кодах по
    /// 3 байта сэмпл длиннее пакета (по нему сверяет `reconcile`).
    pub sample_size_bytes: u64,
}

/// Отдаёт журналу видеопакет `packet`, записанный после того, как секундомер `timer` был запущен.
pub(super) fn journal_video_written(
    journal: &MuxPacketJournal,
    timer: WriteTimer,
    packet: &VideoEncodedPacket,
    placement: &VideoPlacement,
) {
    journal.written(
        WrittenPacket {
            track: MuxerTrack::Video,
            raw_pts_us: packet.pts_us,
            file_pts_us: placement.file_pts_us,
            // Естественная метка — без требования строгого роста; сдвиг делает `VideoSampleClock`.
            forced_step_us: forced_step_us((packet.pts_us - placement.origin_us).max(0), placement.file_pts_us),
            size_bytes: usize::try_from(placement.sample_size_bytes).unwrap_or(usize::MAX),
            key_frame: packet.is_keyframe,
        },
        timer,
        // У видео «буфера до старта» нет: ноль файла задаёт сам первый видеопакет.
        PacketArrival::Live,
    );
}
