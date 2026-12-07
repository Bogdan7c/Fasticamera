//! Построитель аудио-атомов (`trak`/`mdia`/`stbl`) для `.mov` (`lpcm`) и `.mp4`/`.mov` (`mp4a` + `esds` + `elst`).

use super::atoms::{
    MovAtomsError, push_box, push_dinf, push_full_box, push_hdlr, push_mdhd, push_stco_or_co64, push_tkhd,
    rotation_matrix,
};
use video_contract::PcmBitDepth;

/// Параметры полезной нагрузки аудиодорожки для генерации `stbl` / `edts`.
pub(crate) enum AudioTrackPayload<'a> {
    /// Несжатый LPCM (`lpcm` v2 в `.mov`).
    Lpcm {
        bit_depth: PcmBitDepth,
        chunk_frame_counts: &'a [u32],
    },
    /// Сжатый AAC-LC (`mp4a` + `esds` в `.mp4` и `.mov`).
    AacLc {
        bitrate_bps: u32,
        priming_samples: u32,
        audio_specific_config: &'a [u8],
        packet_sample_counts: &'a [u32],
        packet_sizes: &'a [u32],
    },
}

/// Сводка по записанной аудиодорожке для сборки `trak` внутри `moov`.
pub(crate) struct AudioTrackSummary<'a> {
    pub sample_rate_hz: u32,
    pub channel_count: u8,
    pub total_frames: u64,
    pub chunk_offsets: &'a [u64],
    pub payload: AudioTrackPayload<'a>,
}

/// Собирает стандартный 2-байтный MPEG-4 `AudioSpecificConfig` (ISO 14496-3) для AAC-LC.
pub fn build_aac_lc_audio_specific_config(sample_rate_hz: u32, channel_count: u8) -> Result<[u8; 2], MovAtomsError> {
    if !matches!(channel_count, 1 | 2) {
        return Err(MovAtomsError::InvalidTrackParams(format!(
            "AAC-LC поддерживает только 1 или 2 канала, получено {channel_count}"
        )));
    }
    let freq_index: u8 = match sample_rate_hz {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        7_350 => 12,
        _ => {
            return Err(MovAtomsError::InvalidTrackParams(format!(
                "неподдерживаемая частота дискретизации для AAC-LC AudioSpecificConfig: {sample_rate_hz} Гц"
            )));
        }
    };
    // 5 бит objectType=2 (AAC-LC) | 4 бита freq_index | 4 бита channel_config | 3 бита (0,0,0).
    let packed: u16 = (2_u16 << 11) | (u16::from(freq_index) << 7) | (u16::from(channel_count) << 3);
    Ok(packed.to_be_bytes())
}

/// Возвращает презентационную длительность аудиодорожки (в мкс) с учётом AAC priming delay.
pub(crate) fn audio_presentation_duration_us(audio: &AudioTrackSummary<'_>) -> u64 {
    let trimmed_frames = match audio.payload {
        AudioTrackPayload::Lpcm { .. } => audio.total_frames,
        AudioTrackPayload::AacLc { priming_samples, .. } => {
            audio.total_frames.saturating_sub(u64::from(priming_samples))
        }
    };
    let effective_frames = if trimmed_frames == 0 {
        audio.total_frames
    } else {
        trimmed_frames
    };
    u64::try_from((u128::from(effective_frames) * 1_000_000) / u128::from(audio.sample_rate_hz.max(1)))
        .unwrap_or(u64::MAX)
}

/// Добавляет аудиодорожку (`trak`) в `moov`.
pub(crate) fn push_audio_trak(
    dst: &mut Vec<u8>,
    track_id: u32,
    presentation_duration_us: u64,
    is_isobmff: bool,
    audio: &AudioTrackSummary<'_>,
) -> Result<(), MovAtomsError> {
    if let AudioTrackPayload::AacLc {
        audio_specific_config, ..
    } = audio.payload
        && audio_specific_config.is_empty()
    {
        return Err(MovAtomsError::MissingAudioConfig);
    }

    push_box(dst, b"trak", |trak| {
        push_tkhd(
            trak,
            track_id,
            presentation_duration_us,
            0,
            0,
            0x0100,
            rotation_matrix(0),
        );

        // Для AAC с задержкой кодировщика добавляем `edts`/`elst`, чтобы плееры пропускали priming-семплы.
        if let AudioTrackPayload::AacLc { priming_samples, .. } = audio.payload
            && priming_samples > 0
            && audio.total_frames > u64::from(priming_samples)
        {
            push_audio_edts(trak, presentation_duration_us, priming_samples);
        }

        push_box(trak, b"mdia", |mdia| {
            push_mdhd(mdia, audio.sample_rate_hz, audio.total_frames);
            push_hdlr(mdia, is_isobmff, b"soun", b"SoundHandler");
            push_box(mdia, b"minf", |minf| {
                push_full_box(minf, b"smhd", 0, 0, |smhd| {
                    smhd.extend_from_slice(&[0_u8; 4]);
                });
                push_dinf(minf);
                push_box(minf, b"stbl", |stbl| match audio.payload {
                    AudioTrackPayload::Lpcm {
                        bit_depth,
                        chunk_frame_counts,
                    } => {
                        push_lpcm_stbl_boxes(stbl, audio, bit_depth, chunk_frame_counts);
                    }
                    AudioTrackPayload::AacLc {
                        bitrate_bps,
                        audio_specific_config,
                        packet_sample_counts,
                        packet_sizes,
                        ..
                    } => {
                        push_aac_stbl_boxes(
                            stbl,
                            track_id,
                            audio,
                            bitrate_bps,
                            audio_specific_config,
                            packet_sample_counts,
                            packet_sizes,
                        );
                    }
                });
            });
        });
    });

    Ok(())
}

fn push_audio_edts(trak: &mut Vec<u8>, segment_duration_us: u64, media_time_samples: u32) {
    let version = if segment_duration_us > u64::from(u32::MAX) || media_time_samples > i32::MAX as u32 {
        1
    } else {
        0
    };
    push_box(trak, b"edts", |edts| {
        push_full_box(edts, b"elst", version, 0, |elst| {
            elst.extend_from_slice(&1_u32.to_be_bytes()); // entry_count = 1
            if version == 1 {
                elst.extend_from_slice(&segment_duration_us.to_be_bytes());
                elst.extend_from_slice(&i64::from(media_time_samples).to_be_bytes());
            } else {
                elst.extend_from_slice(&(segment_duration_us as u32).to_be_bytes());
                elst.extend_from_slice(&(media_time_samples as i32).to_be_bytes());
            }
            elst.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // media_rate = 1.0
        });
    });
}

fn push_lpcm_stbl_boxes(
    stbl: &mut Vec<u8>,
    audio: &AudioTrackSummary<'_>,
    bit_depth: PcmBitDepth,
    chunk_frame_counts: &[u32],
) {
    let bits = bit_depth.bits();
    let bytes_per_frame = u32::from(audio.channel_count) * u32::from(bits / 8);

    // QuickTime Sound Sample Description Version 2 (`lpcm`), ровно 72 байта.
    push_full_box(stbl, b"stsd", 0, 0, |stsd| {
        stsd.extend_from_slice(&1_u32.to_be_bytes());
        push_box(stsd, b"lpcm", |entry| {
            entry.extend_from_slice(&[0_u8; 6]);
            entry.extend_from_slice(&1_u16.to_be_bytes()); // data_ref_index
            entry.extend_from_slice(&2_u16.to_be_bytes()); // version = 2
            entry.extend_from_slice(&0_u16.to_be_bytes()); // revision = 0
            entry.extend_from_slice(&0_u32.to_be_bytes()); // vendor = 0
            entry.extend_from_slice(&3_u16.to_be_bytes()); // always3
            entry.extend_from_slice(&16_u16.to_be_bytes()); // always16
            entry.extend_from_slice(&0xFFFE_u16.to_be_bytes()); // alwaysMinus2
            entry.extend_from_slice(&0_u16.to_be_bytes()); // always0
            entry.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // always65536
            entry.extend_from_slice(&72_u32.to_be_bytes()); // sizeOfStructOnly
            entry.extend_from_slice(&f64::from(audio.sample_rate_hz).to_be_bytes());
            entry.extend_from_slice(&u32::from(audio.channel_count).to_be_bytes());
            entry.extend_from_slice(&0x7F00_0000_u32.to_be_bytes()); // always7F000000
            entry.extend_from_slice(&u32::from(bits).to_be_bytes());
            // kAudioFormatFlagIsSignedInteger (0x4) | kAudioFormatFlagIsPacked (0x8), little-endian
            entry.extend_from_slice(&0x0000_000C_u32.to_be_bytes());
            entry.extend_from_slice(&bytes_per_frame.to_be_bytes()); // constBytesPerAudioPacket
            entry.extend_from_slice(&1_u32.to_be_bytes()); // constLPCMFramesPerAudioPacket
        });
    });

    // Каждый LPCM-фрейм длится ровно 1 тик при mdhd.timescale == sample_rate_hz.
    push_full_box(stbl, b"stts", 0, 0, |stts| {
        let count = u32::try_from(audio.total_frames).unwrap_or(u32::MAX);
        if count == 0 {
            stts.extend_from_slice(&0_u32.to_be_bytes());
        } else {
            stts.extend_from_slice(&1_u32.to_be_bytes());
            stts.extend_from_slice(&count.to_be_bytes());
            stts.extend_from_slice(&1_u32.to_be_bytes());
        }
    });

    // stsc (RLE по числу LPCM-кадров в каждом записанном чанке)
    let mut stsc_runs: Vec<(u32, u32)> = Vec::new();
    for (idx, &frames_in_chunk) in chunk_frame_counts.iter().enumerate() {
        let chunk_no = (idx + 1) as u32;
        if let Some(last) = stsc_runs.last_mut()
            && last.1 == frames_in_chunk
        {
            let _ = last;
        } else {
            stsc_runs.push((chunk_no, frames_in_chunk));
        }
    }
    push_full_box(stbl, b"stsc", 0, 0, |stsc| {
        stsc.extend_from_slice(&(stsc_runs.len() as u32).to_be_bytes());
        for (first_chunk, samples_per_chunk) in stsc_runs {
            stsc.extend_from_slice(&first_chunk.to_be_bytes());
            stsc.extend_from_slice(&samples_per_chunk.to_be_bytes());
            stsc.extend_from_slice(&1_u32.to_be_bytes());
        }
    });

    // stsz: константный размер LPCM-фрейма = O(1) памяти при любой длительности записи.
    push_full_box(stbl, b"stsz", 0, 0, |stsz| {
        stsz.extend_from_slice(&bytes_per_frame.to_be_bytes());
        stsz.extend_from_slice(&(audio.total_frames as u32).to_be_bytes());
    });

    push_stco_or_co64(stbl, audio.chunk_offsets);
}

fn push_aac_stbl_boxes(
    stbl: &mut Vec<u8>,
    track_id: u32,
    audio: &AudioTrackSummary<'_>,
    bitrate_bps: u32,
    audio_specific_config: &[u8],
    packet_sample_counts: &[u32],
    packet_sizes: &[u32],
) {
    let max_packet_size = packet_sizes.iter().copied().max().unwrap_or(0);

    // ISO 14496-12 AudioSampleEntry (`mp4a`) + `esds` (MPEG-4 Audio AAC-LC).
    push_full_box(stbl, b"stsd", 0, 0, |stsd| {
        stsd.extend_from_slice(&1_u32.to_be_bytes());
        push_box(stsd, b"mp4a", |entry| {
            entry.extend_from_slice(&[0_u8; 6]);
            entry.extend_from_slice(&1_u16.to_be_bytes()); // data_reference_index
            entry.extend_from_slice(&[0_u8; 8]); // reserved (version=0, revision=0, vendor=0)
            entry.extend_from_slice(&u16::from(audio.channel_count).to_be_bytes());
            entry.extend_from_slice(&16_u16.to_be_bytes()); // samplesize
            entry.extend_from_slice(&0_u16.to_be_bytes()); // pre_defined
            entry.extend_from_slice(&0_u16.to_be_bytes()); // reserved
            let sample_rate_fixed = u16::try_from(audio.sample_rate_hz).map_or(0_u32, |r| u32::from(r) << 16);
            entry.extend_from_slice(&sample_rate_fixed.to_be_bytes());
            push_esds_box(entry, track_id, bitrate_bps, max_packet_size, audio_specific_config);
        });
    });

    // stts (RLE по числу декодируемых PCM-семплов на каждый AAC-пакет, обычно 1024).
    let mut stts_runs: Vec<(u32, u32)> = Vec::new();
    for &sample_count in packet_sample_counts {
        if let Some(last) = stts_runs.last_mut()
            && last.1 == sample_count
        {
            last.0 += 1;
        } else {
            stts_runs.push((1, sample_count));
        }
    }
    push_full_box(stbl, b"stts", 0, 0, |stts| {
        stts.extend_from_slice(&(stts_runs.len() as u32).to_be_bytes());
        for (count, delta) in stts_runs {
            stts.extend_from_slice(&count.to_be_bytes());
            stts.extend_from_slice(&delta.to_be_bytes());
        }
    });

    // Каждый записанный AAC-пакет лежит в отдельном чанке (1 sample per chunk).
    push_full_box(stbl, b"stsc", 0, 0, |stsc| {
        if packet_sizes.is_empty() {
            stsc.extend_from_slice(&0_u32.to_be_bytes());
        } else {
            stsc.extend_from_slice(&1_u32.to_be_bytes());
            stsc.extend_from_slice(&1_u32.to_be_bytes()); // first_chunk
            stsc.extend_from_slice(&1_u32.to_be_bytes()); // samples_per_chunk
            stsc.extend_from_slice(&1_u32.to_be_bytes()); // sample_description_index
        }
    });

    push_full_box(stbl, b"stsz", 0, 0, |stsz| {
        stsz.extend_from_slice(&0_u32.to_be_bytes()); // переменный размер AAC-фреймов
        stsz.extend_from_slice(&(packet_sizes.len() as u32).to_be_bytes());
        for &sz in packet_sizes {
            stsz.extend_from_slice(&sz.to_be_bytes());
        }
    });

    push_stco_or_co64(stbl, audio.chunk_offsets);
}

fn push_esds_box(
    dst: &mut Vec<u8>,
    track_id: u32,
    bitrate_bps: u32,
    max_packet_size: u32,
    audio_specific_config: &[u8],
) {
    let mut dec_spec = Vec::with_capacity(audio_specific_config.len() + 6);
    push_esds_descriptor(&mut dec_spec, 0x05, audio_specific_config);

    let buffer_size_db = max_packet_size.clamp(6144, 0x00FF_FFFF);
    let mut dec_cfg_payload = Vec::with_capacity(13 + dec_spec.len());
    dec_cfg_payload.push(0x40); // objectTypeIndication: Audio ISO/IEC 14496-3
    dec_cfg_payload.push(0x15); // streamType: (0x05 << 2) | 0x01 (AudioStream)
    let buf_bytes = buffer_size_db.to_be_bytes();
    dec_cfg_payload.extend_from_slice(&buf_bytes[1..4]);
    dec_cfg_payload.extend_from_slice(&bitrate_bps.to_be_bytes()); // maxBitrate
    dec_cfg_payload.extend_from_slice(&bitrate_bps.to_be_bytes()); // avgBitrate
    dec_cfg_payload.extend_from_slice(&dec_spec);

    let mut dec_cfg = Vec::with_capacity(dec_cfg_payload.len() + 6);
    push_esds_descriptor(&mut dec_cfg, 0x04, &dec_cfg_payload);

    let mut sl_cfg = Vec::with_capacity(4);
    push_esds_descriptor(&mut sl_cfg, 0x06, &[0x02]);

    let mut es_payload = Vec::with_capacity(3 + dec_cfg.len() + sl_cfg.len());
    es_payload.extend_from_slice(&(track_id as u16).to_be_bytes());
    es_payload.push(0x00); // flags: streamDependenceFlag=0, URL_Flag=0, OCRstreamFlag=0
    es_payload.extend_from_slice(&dec_cfg);
    es_payload.extend_from_slice(&sl_cfg);

    push_full_box(dst, b"esds", 0, 0, |esds| {
        push_esds_descriptor(esds, 0x03, &es_payload);
    });
}

fn push_esds_descriptor(dst: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    dst.push(tag);
    // Кодируем длину по ISO 14496-1 expandable size (7-битный big-endian VLQ, MSB=1 кроме последнего байта).
    let len = payload.len();
    if len < 0x80 {
        dst.push(len as u8);
    } else {
        let mut chunks = [0_u8; 4];
        let mut count = 0usize;
        let mut rem = len;
        while rem > 0 && count < 4 {
            chunks[count] = (rem & 0x7F) as u8;
            rem >>= 7;
            count += 1;
        }
        for i in (0..count).rev() {
            let cont = if i > 0 { 0x80 } else { 0x00 };
            dst.push(chunks[i] | cont);
        }
    }
    dst.extend_from_slice(payload);
}
