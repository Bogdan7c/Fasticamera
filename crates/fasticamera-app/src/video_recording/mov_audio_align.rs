//! Запись звуковых пакетов в контейнер Rust-муксера с выравниванием на ноль файла (метка первого видеопакета).
//!
//! Вынесено из `mov_session.rs` (файл подошёл к пределу размера): код записи звука перенесён без изменения
//! логики, добавлена только запись `muxer_packet` в журнал «чёрного ящика» на каждый пакет звука.
//!
//! Что считается «пакетом звука» в журнале:
//! * `AAC` — пакет кодека (то, что легло в `.mp4`);
//! * `LPCM` — чанк звукового тракта, ЛЁГШИЙ в `.mov` (после обрезки по нулю файла). Тишина-прокладка в начале
//!   дорожки пакетом кодера не является и в журнал не пишется: её видно по `file_pts_us` первого чанка.

use std::io::{Seek, Write};

use frame_journal::record::MuxerTrack;
use video_output::{QuickTimeMovMuxer, SeekableFdWriter};

use super::audio_pipeline::MovAudioChunk;
use super::mov_session::MuxLoopFailure;
use crate::flight_recorder::mux_packets::PacketArrival;
use crate::flight_recorder::{MuxPacketJournal, WrittenPacket, forced_step_us};

/// Состояние звуковой дорожки файла: последняя записанная метка (строгий рост) и журнал пакетов.
pub(super) struct AudioTrackState {
    last_rel_pts_us: Option<i64>,
    journal: MuxPacketJournal,
    /// Как сейчас доходят пакеты звука до файла: сразу или сбросом накопленного при старте (метка в журнале).
    arrival: PacketArrival,
}

impl AudioTrackState {
    pub(super) fn new(journal: MuxPacketJournal) -> Self {
        Self {
            last_rel_pts_us: None,
            journal,
            arrival: PacketArrival::Live,
        }
    }

    /// Начался сброс звука, накопленного до первого видеопакета: пакеты, записанные дальше, помечаются в журнале.
    pub(super) fn begin_buffered_flush(&mut self) {
        self.arrival = PacketArrival::BufferedBeforeStart;
    }

    /// Сброс накопленного звука закончен: дальше пакеты пишутся сразу.
    pub(super) fn end_buffered_flush(&mut self) {
        self.arrival = PacketArrival::Live;
    }
}

/// Пишет пакет `AAC` с меткой `pts_us` (шкала `CLOCK_BOOTTIME`, с поправкой на прайминг) относительно нуля файла.
pub(super) fn write_aligned_aac<W: Write + Seek + Send>(
    muxer: &mut QuickTimeMovMuxer<SeekableFdWriter<W>>,
    pts_us: i64,
    sample_count: u32,
    payload: &[u8],
    origin_boottime_us: i64,
    track: &mut AudioTrackState,
    writer_failure_code: u8,
) -> Result<(), MuxLoopFailure> {
    if payload.is_empty() || sample_count == 0 {
        return Ok(());
    }
    let mut rel_pts_us = pts_us - origin_boottime_us;
    let natural_pts_us = rel_pts_us;
    if rel_pts_us < 0 {
        track
            .journal
            .dropped_negative_pts(MuxerTrack::Audio, pts_us, payload.len());
        return Ok(());
    }
    if let Some(prev) = track.last_rel_pts_us
        && rel_pts_us <= prev
    {
        rel_pts_us = prev + 1;
    }
    let write_timer = track.journal.start_write_timer();
    muxer
        .write_audio_aac_packet(rel_pts_us, sample_count, payload)
        .map_err(|err| MuxLoopFailure::from_mux_error(&err, writer_failure_code))?;
    track.last_rel_pts_us = Some(rel_pts_us);
    track.journal.written(
        WrittenPacket {
            track: MuxerTrack::Audio,
            raw_pts_us: pts_us,
            file_pts_us: rel_pts_us,
            forced_step_us: forced_step_us(natural_pts_us, rel_pts_us),
            size_bytes: payload.len(),
            key_frame: false,
        },
        write_timer,
        track.arrival,
    );
    Ok(())
}

/// Выравнивает LPCM-чанк на `origin_boottime_us` (обрезает сэмплы до первого кадра видео с точностью до 1 семпла).
pub(super) fn write_aligned_lpcm<W: Write + Seek + Send>(
    muxer: &mut QuickTimeMovMuxer<SeekableFdWriter<W>>,
    chunk: &MovAudioChunk,
    origin_boottime_us: i64,
    sample_rate_hz: u32,
    bytes_per_frame: usize,
    track: &mut AudioTrackState,
    writer_failure_code: u8,
) -> Result<(), MuxLoopFailure> {
    if chunk.frames == 0 || chunk.pcm_bytes.is_empty() || bytes_per_frame == 0 {
        return Ok(());
    }
    let rel_start_us = chunk.pts_us - origin_boottime_us;
    let chunk_dur_us = (i64::from(chunk.frames) * 1_000_000) / i64::from(sample_rate_hz.max(1));
    if rel_start_us + chunk_dur_us <= 0 {
        // Чанк целиком раньше нуля файла: в контейнер не лёг.
        track
            .journal
            .dropped_negative_pts(MuxerTrack::Audio, chunk.pts_us, chunk.pcm_bytes.len());
        return Ok(());
    }

    // Если самый первый аудиочанк начался позже первого видеокадра (`rel_start_us > 0`),
    // добавляем в начало LPCM-дорожки тишину от `pts_us = 0` до `rel_start_us`.
    if track.last_rel_pts_us.is_none() && rel_start_us > 0 {
        let pad_frames = ((rel_start_us.min(2_000_000) * i64::from(sample_rate_hz)) / 1_000_000) as usize;
        if pad_frames > 0 {
            const PAD_BLOCK_FRAMES: usize = 4096;
            let zero_block = vec![0_u8; PAD_BLOCK_FRAMES * bytes_per_frame];
            let mut remaining = pad_frames;
            let mut next_pts_us = 0_i64;
            while remaining > 0 {
                let step = remaining.min(PAD_BLOCK_FRAMES);
                let byte_len = step * bytes_per_frame;
                muxer
                    .write_audio_pcm_chunk(next_pts_us, &zero_block[..byte_len])
                    .map_err(|err| MuxLoopFailure::from_mux_error(&err, writer_failure_code))?;
                track.last_rel_pts_us = Some(next_pts_us);
                let adv_us = ((step as i64) * 1_000_000) / i64::from(sample_rate_hz.max(1));
                next_pts_us = next_pts_us.saturating_add(adv_us.max(1));
                remaining -= step;
            }
        }
    }

    let (mut pts_us, slice) = if rel_start_us < 0 {
        let skip_frames_u64 = (((-rel_start_us) * i64::from(sample_rate_hz)) / 1_000_000) as usize;
        let skip_frames = skip_frames_u64.min(chunk.frames as usize);
        let skip_bytes = skip_frames * bytes_per_frame;
        if skip_bytes >= chunk.pcm_bytes.len() {
            track
                .journal
                .dropped_negative_pts(MuxerTrack::Audio, chunk.pts_us, chunk.pcm_bytes.len());
            return Ok(());
        }
        let adjusted_pts = (rel_start_us + ((skip_frames as i64 * 1_000_000) / i64::from(sample_rate_hz))).max(0);
        (adjusted_pts, &chunk.pcm_bytes[skip_bytes..])
    } else {
        (rel_start_us, chunk.pcm_bytes.as_slice())
    };

    let natural_pts_us = pts_us;
    if let Some(prev) = track.last_rel_pts_us
        && pts_us <= prev
    {
        pts_us = prev + 1;
    }
    let write_timer = track.journal.start_write_timer();
    muxer
        .write_audio_pcm_chunk(pts_us, slice)
        .map_err(|err| MuxLoopFailure::from_mux_error(&err, writer_failure_code))?;
    track.last_rel_pts_us = Some(pts_us);
    track.journal.written(
        WrittenPacket {
            track: MuxerTrack::Audio,
            raw_pts_us: chunk.pts_us,
            file_pts_us: pts_us,
            forced_step_us: forced_step_us(natural_pts_us, pts_us),
            size_bytes: slice.len(),
            key_frame: false,
        },
        write_timer,
        track.arrival,
    );
    Ok(())
}

#[cfg(test)]
#[path = "mov_audio_align_tests.rs"]
mod tests;
