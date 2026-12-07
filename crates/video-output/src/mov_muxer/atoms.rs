//! Сборка QuickTime / ISOBMFF атомов (`ftyp`, `moov`, `trak`, `stsd`, `colr`, `mdcv`, `clli`, `lpcm`, `mp4a`).

use video_contract::{ContainerFormat, VideoCodec, VideoColorProfile};

use super::audio_atoms::{AudioTrackPayload, AudioTrackSummary, audio_presentation_duration_us, push_audio_trak};
use super::bitstream::{BitstreamError, build_avcc_from_config, build_hvcc_from_config};

/// Ошибка формирования контейнера QuickTime `.mov` / ISO `.mp4`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MovAtomsError {
    /// Не передан конфиг видеокодека (`csd-0` / VPS+SPS+PPS) перед финализацией.
    #[error("отсутствует конфигурация видеокодека (VPS/SPS/PPS) для заголовка контейнера")]
    MissingVideoConfig,
    /// Не передан `AudioSpecificConfig` (`csd-0`) для AAC-LC дорожки перед финализацией.
    #[error("отсутствует AudioSpecificConfig для AAC-LC дорожки")]
    MissingAudioConfig,
    /// Ошибка разбора Annex-B заголовков видеопотока.
    #[error("некорректная конфигурация видеокодека: {0}")]
    InvalidVideoConfig(#[from] BitstreamError),
    /// Недопустимые параметры видео- или аудиодорожки.
    #[error("некорректные параметры дорожки .mov: {0}")]
    InvalidTrackParams(String),
}

pub(crate) struct VideoTrackSummary<'a> {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub orientation_hint_degrees: u16,
    pub color: VideoColorProfile,
    pub hdr_peak_nits: u16,
    pub csd_annex_b: &'a [u8],
    pub total_duration_us: u64,
    pub sample_deltas_us: &'a [u32],
    pub sample_sizes: &'a [u32],
    pub keyframe_indices_1based: &'a [u32],
    pub chunk_offsets: &'a [u64],
}

pub(super) fn push_box(dst: &mut Vec<u8>, tag: &[u8; 4], build_payload: impl FnOnce(&mut Vec<u8>)) {
    let start = dst.len();
    dst.extend_from_slice(&0_u32.to_be_bytes());
    dst.extend_from_slice(tag);
    build_payload(dst);
    let len = (dst.len() - start) as u32;
    dst[start..start + 4].copy_from_slice(&len.to_be_bytes());
}

pub(super) fn push_full_box(
    dst: &mut Vec<u8>,
    tag: &[u8; 4],
    version: u8,
    flags: u32,
    build_payload: impl FnOnce(&mut Vec<u8>),
) {
    push_box(dst, tag, |buf| {
        buf.push(version);
        let flag_bytes = flags.to_be_bytes();
        buf.extend_from_slice(&flag_bytes[1..4]);
        build_payload(buf);
    });
}

/// Заголовок `ftyp` для выбранного контейнера (`.mov` QuickTime или `.mp4` ISOBMFF).
pub(crate) fn build_ftyp(container: ContainerFormat) -> Result<Vec<u8>, MovAtomsError> {
    let mut out = Vec::with_capacity(32);
    match container {
        ContainerFormat::Mov => {
            push_box(&mut out, b"ftyp", |buf| {
                buf.extend_from_slice(b"qt  ");
                buf.extend_from_slice(&0x2005_0300_u32.to_be_bytes());
                buf.extend_from_slice(b"qt  ");
            });
            Ok(out)
        }
        ContainerFormat::Mp4 => {
            push_box(&mut out, b"ftyp", |buf| {
                buf.extend_from_slice(b"isom");
                buf.extend_from_slice(&0x0000_0200_u32.to_be_bytes());
                buf.extend_from_slice(b"isom");
                buf.extend_from_slice(b"iso2");
                buf.extend_from_slice(b"mp41");
            });
            Ok(out)
        }
        ContainerFormat::FragmentedMp4 => Err(MovAtomsError::InvalidTrackParams(
            "фрагментированный fMP4 (moof/mdat) пока не реализован в QuickTimeMovMuxer".to_owned(),
        )),
    }
}

/// Матрица поворота 3×3 для `tkhd` (в 16.16 / 2.30 fixed-point, совместима с Android MediaMuxer/FFmpeg).
pub(super) fn rotation_matrix(degrees: u16) -> [i32; 9] {
    const ONE: i32 = 0x0001_0000;
    const W: i32 = 0x4000_0000;
    match degrees % 360 {
        90 => [0, ONE, 0, -ONE, 0, 0, 0, 0, W],
        180 => [-ONE, 0, 0, 0, -ONE, 0, 0, 0, W],
        270 => [0, -ONE, 0, ONE, 0, 0, 0, 0, W],
        _ => [ONE, 0, 0, 0, ONE, 0, 0, 0, W],
    }
}

fn push_matrix(dst: &mut Vec<u8>, m: [i32; 9]) {
    for val in m {
        dst.extend_from_slice(&val.to_be_bytes());
    }
}

pub(crate) fn build_moov_box(
    container: ContainerFormat,
    video: &VideoTrackSummary<'_>,
    audio: Option<&AudioTrackSummary<'_>>,
) -> Result<Vec<u8>, MovAtomsError> {
    if container == ContainerFormat::FragmentedMp4 {
        return Err(MovAtomsError::InvalidTrackParams(
            "фрагментированный fMP4 (moof/mdat) пока не реализован в QuickTimeMovMuxer".to_owned(),
        ));
    }
    if video.csd_annex_b.is_empty() {
        return Err(MovAtomsError::MissingVideoConfig);
    }
    if video.width == 0 || video.height == 0 {
        return Err(MovAtomsError::InvalidTrackParams(
            "ширина и высота видео должны быть > 0".to_owned(),
        ));
    }
    if let Some(a) = audio {
        if a.sample_rate_hz == 0 || !matches!(a.channel_count, 1 | 2) {
            return Err(MovAtomsError::InvalidTrackParams(format!(
                "некорректная аудиодорожка: rate={} ch={}",
                a.sample_rate_hz, a.channel_count
            )));
        }
        if container == ContainerFormat::Mp4 && matches!(a.payload, AudioTrackPayload::Lpcm { .. }) {
            return Err(MovAtomsError::InvalidTrackParams(
                "контейнер .mp4 не поддерживает несжатый LPCM; выберите .mov или AAC-LC".to_owned(),
            ));
        }
    }

    let is_isobmff = matches!(container, ContainerFormat::Mp4);
    let video_codec_box = match video.codec {
        VideoCodec::Hevc => build_hvcc_from_config(video.csd_annex_b)?,
        VideoCodec::H264 => build_avcc_from_config(video.csd_annex_b)?,
    };

    let movie_timescale: u32 = 1_000_000;
    let audio_dur_us = audio.map_or(0, audio_presentation_duration_us);
    let movie_duration_us = video.total_duration_us.max(audio_dur_us);
    let next_track_id: u32 = if audio.is_some() { 3 } else { 2 };

    let mut out = Vec::with_capacity(4096);
    let mut audio_res = Ok(());
    push_box(&mut out, b"moov", |moov| {
        push_mvhd(moov, movie_timescale, movie_duration_us, next_track_id);
        push_video_trak(moov, 1, movie_duration_us, is_isobmff, video, &video_codec_box);
        if let Some(audio_track) = audio {
            audio_res = push_audio_trak(moov, 2, audio_dur_us, is_isobmff, audio_track);
        }
    });
    audio_res?;
    Ok(out)
}

fn push_mvhd(dst: &mut Vec<u8>, timescale: u32, duration: u64, next_track_id: u32) {
    let version = if duration > u64::from(u32::MAX) { 1 } else { 0 };
    push_full_box(dst, b"mvhd", version, 0, |buf| {
        if version == 1 {
            buf.extend_from_slice(&0_u64.to_be_bytes()); // creation_time
            buf.extend_from_slice(&0_u64.to_be_bytes()); // modification_time
            buf.extend_from_slice(&timescale.to_be_bytes());
            buf.extend_from_slice(&duration.to_be_bytes());
        } else {
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&timescale.to_be_bytes());
            buf.extend_from_slice(&(duration as u32).to_be_bytes());
        }
        buf.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // rate = 1.0
        buf.extend_from_slice(&0x0100_u16.to_be_bytes()); // volume = 1.0
        buf.extend_from_slice(&[0_u8; 10]); // reserved
        push_matrix(buf, rotation_matrix(0));
        buf.extend_from_slice(&[0_u8; 24]); // pre_defined
        buf.extend_from_slice(&next_track_id.to_be_bytes());
    });
}

pub(super) fn push_tkhd(
    dst: &mut Vec<u8>,
    track_id: u32,
    duration: u64,
    width: u32,
    height: u32,
    volume: u16,
    matrix: [i32; 9],
) {
    let version = if duration > u64::from(u32::MAX) { 1 } else { 0 };
    // 0x00000F = track_enabled | track_in_movie | track_in_preview | track_in_poster
    push_full_box(dst, b"tkhd", version, 0x0000_000F, |buf| {
        if version == 1 {
            buf.extend_from_slice(&0_u64.to_be_bytes());
            buf.extend_from_slice(&0_u64.to_be_bytes());
            buf.extend_from_slice(&track_id.to_be_bytes());
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&duration.to_be_bytes());
        } else {
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&track_id.to_be_bytes());
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&(duration as u32).to_be_bytes());
        }
        buf.extend_from_slice(&[0_u8; 8]); // reserved
        buf.extend_from_slice(&0_u16.to_be_bytes()); // layer
        buf.extend_from_slice(&0_u16.to_be_bytes()); // alternate_group
        buf.extend_from_slice(&volume.to_be_bytes());
        buf.extend_from_slice(&0_u16.to_be_bytes()); // reserved
        push_matrix(buf, matrix);
        buf.extend_from_slice(&(width << 16).to_be_bytes());
        buf.extend_from_slice(&(height << 16).to_be_bytes());
    });
}

pub(super) fn push_mdhd(dst: &mut Vec<u8>, timescale: u32, duration: u64) {
    let version = if duration > u64::from(u32::MAX) { 1 } else { 0 };
    push_full_box(dst, b"mdhd", version, 0, |buf| {
        if version == 1 {
            buf.extend_from_slice(&0_u64.to_be_bytes());
            buf.extend_from_slice(&0_u64.to_be_bytes());
            buf.extend_from_slice(&timescale.to_be_bytes());
            buf.extend_from_slice(&duration.to_be_bytes());
        } else {
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&0_u32.to_be_bytes());
            buf.extend_from_slice(&timescale.to_be_bytes());
            buf.extend_from_slice(&(duration as u32).to_be_bytes());
        }
        buf.extend_from_slice(&0x55C4_u16.to_be_bytes()); // language = 'und'
        buf.extend_from_slice(&0_u16.to_be_bytes());
    });
}

pub(super) fn push_hdlr(dst: &mut Vec<u8>, is_isobmff: bool, component_subtype: &[u8; 4], name: &[u8]) {
    push_full_box(dst, b"hdlr", 0, 0, |buf| {
        let component_type = if is_isobmff { b"\0\0\0\0" } else { b"mhlr" };
        buf.extend_from_slice(component_type);
        buf.extend_from_slice(component_subtype);
        buf.extend_from_slice(&[0_u8; 12]); // manufacturer, flags, flags_mask
        buf.extend_from_slice(name);
        buf.push(0);
    });
}

pub(super) fn push_dinf(dst: &mut Vec<u8>) {
    push_box(dst, b"dinf", |dinf| {
        push_full_box(dinf, b"dref", 0, 0, |dref| {
            dref.extend_from_slice(&1_u32.to_be_bytes());
            push_full_box(dref, b"url ", 0, 0x0000_0001, |_| {});
        });
    });
}

pub(super) fn push_stco_or_co64(dst: &mut Vec<u8>, chunk_offsets: &[u64]) {
    let needs_64 = chunk_offsets.iter().any(|&off| off > u64::from(u32::MAX));
    if needs_64 {
        push_full_box(dst, b"co64", 0, 0, |buf| {
            buf.extend_from_slice(&(chunk_offsets.len() as u32).to_be_bytes());
            for &off in chunk_offsets {
                buf.extend_from_slice(&off.to_be_bytes());
            }
        });
    } else {
        push_full_box(dst, b"stco", 0, 0, |buf| {
            buf.extend_from_slice(&(chunk_offsets.len() as u32).to_be_bytes());
            for &off in chunk_offsets {
                buf.extend_from_slice(&(off as u32).to_be_bytes());
            }
        });
    }
}

fn push_video_trak(
    dst: &mut Vec<u8>,
    track_id: u32,
    movie_duration_us: u64,
    is_isobmff: bool,
    video: &VideoTrackSummary<'_>,
    codec_config_box: &[u8],
) {
    push_box(dst, b"trak", |trak| {
        push_tkhd(
            trak,
            track_id,
            movie_duration_us,
            video.width,
            video.height,
            0,
            rotation_matrix(video.orientation_hint_degrees),
        );
        push_box(trak, b"mdia", |mdia| {
            push_mdhd(mdia, 1_000_000, video.total_duration_us);
            push_hdlr(mdia, is_isobmff, b"vide", b"VideoHandler");
            push_box(mdia, b"minf", |minf| {
                push_full_box(minf, b"vmhd", 0, 1, |vmhd| {
                    vmhd.extend_from_slice(&[0_u8; 8]);
                });
                push_dinf(minf);
                push_video_stbl(minf, video, codec_config_box);
            });
        });
    });
}

fn push_video_stbl(dst: &mut Vec<u8>, video: &VideoTrackSummary<'_>, codec_config_box: &[u8]) {
    let (sample_tag, config_tag): (&[u8; 4], &[u8; 4]) = match video.codec {
        VideoCodec::Hevc => (b"hvc1", b"hvcC"),
        VideoCodec::H264 => (b"avc1", b"avcC"),
    };

    push_box(dst, b"stbl", |stbl| {
        // stsd
        push_full_box(stbl, b"stsd", 0, 0, |stsd| {
            stsd.extend_from_slice(&1_u32.to_be_bytes());
            push_box(stsd, sample_tag, |entry| {
                entry.extend_from_slice(&[0_u8; 6]); // reserved
                entry.extend_from_slice(&1_u16.to_be_bytes()); // data_reference_index
                entry.extend_from_slice(&[0_u8; 16]); // pre_defined + reserved
                entry.extend_from_slice(&(video.width as u16).to_be_bytes());
                entry.extend_from_slice(&(video.height as u16).to_be_bytes());
                entry.extend_from_slice(&0x0048_0000_u32.to_be_bytes()); // horiz 72 dpi
                entry.extend_from_slice(&0x0048_0000_u32.to_be_bytes()); // vert 72 dpi
                entry.extend_from_slice(&0_u32.to_be_bytes()); // reserved
                entry.extend_from_slice(&1_u16.to_be_bytes()); // frame_count
                let mut compressor = [0_u8; 32];
                let name = b"Fasticamera";
                compressor[0] = name.len() as u8;
                compressor[1..=name.len()].copy_from_slice(name);
                entry.extend_from_slice(&compressor);
                entry.extend_from_slice(&0x0018_u16.to_be_bytes()); // depth = 24
                entry.extend_from_slice(&(-1_i16).to_be_bytes()); // pre_defined = -1

                push_box(entry, config_tag, |cfg| {
                    cfg.extend_from_slice(codec_config_box);
                });
                push_video_color_boxes(entry, video.color, video.hdr_peak_nits);
            });
        });

        // stts (RLE по длительностям кадров)
        let mut stts_runs: Vec<(u32, u32)> = Vec::new();
        for &delta in video.sample_deltas_us {
            if let Some(last) = stts_runs.last_mut()
                && last.1 == delta
            {
                last.0 += 1;
            } else {
                stts_runs.push((1, delta));
            }
        }
        push_full_box(stbl, b"stts", 0, 0, |stts| {
            stts.extend_from_slice(&(stts_runs.len() as u32).to_be_bytes());
            for (count, delta) in stts_runs {
                stts.extend_from_slice(&count.to_be_bytes());
                stts.extend_from_slice(&delta.to_be_bytes());
            }
        });

        // stsc (1 кадр = 1 чанк)
        push_full_box(stbl, b"stsc", 0, 0, |stsc| {
            if video.chunk_offsets.is_empty() {
                stsc.extend_from_slice(&0_u32.to_be_bytes());
            } else {
                stsc.extend_from_slice(&1_u32.to_be_bytes());
                stsc.extend_from_slice(&1_u32.to_be_bytes()); // first_chunk
                stsc.extend_from_slice(&1_u32.to_be_bytes()); // samples_per_chunk
                stsc.extend_from_slice(&1_u32.to_be_bytes()); // sample_description_index
            }
        });

        // stsz
        push_full_box(stbl, b"stsz", 0, 0, |stsz| {
            stsz.extend_from_slice(&0_u32.to_be_bytes());
            stsz.extend_from_slice(&(video.sample_sizes.len() as u32).to_be_bytes());
            for &size in video.sample_sizes {
                stsz.extend_from_slice(&size.to_be_bytes());
            }
        });

        // stss (ключевые кадры)
        if !video.keyframe_indices_1based.is_empty() {
            push_full_box(stbl, b"stss", 0, 0, |stss| {
                stss.extend_from_slice(&(video.keyframe_indices_1based.len() as u32).to_be_bytes());
                for &idx in video.keyframe_indices_1based {
                    stss.extend_from_slice(&idx.to_be_bytes());
                }
            });
        }

        push_stco_or_co64(stbl, video.chunk_offsets);
    });
}

fn push_video_color_boxes(dst: &mut Vec<u8>, color: VideoColorProfile, hdr_peak_nits: u16) {
    // Для ACEScct LOG намеренно НЕ пишем `colr`, чтобы плееры не вешали ложные теги Rec.2020/PQ (итог 00/03).
    let nclx: Option<(u16, u16, u16)> = match color {
        VideoColorProfile::Sdr8Rec709 => Some((1, 1, 1)),
        VideoColorProfile::Hdr10Hlg => Some((9, 18, 9)),
        VideoColorProfile::Hdr10Pq => Some((9, 16, 9)),
        VideoColorProfile::LogAcescct => None,
    };
    if let Some((primaries, transfer, matrix)) = nclx {
        push_box(dst, b"colr", |colr| {
            colr.extend_from_slice(b"nclx");
            colr.extend_from_slice(&primaries.to_be_bytes());
            colr.extend_from_slice(&transfer.to_be_bytes());
            colr.extend_from_slice(&matrix.to_be_bytes());
            colr.push(0x00); // full_range = 0 (TV/limited)
        });
    }

    if matches!(color, VideoColorProfile::Hdr10Pq) {
        // ISO/IEC 14496-12 `mdcv` (SMPTE ST 2086): координаты праймериз BT.2020 в порядке **G, B, R**!
        let max_lum_ten_thousandths = u32::from(hdr_peak_nits.max(100)) * 10_000;
        let min_lum_ten_thousandths = 50_u32; // 0.005 нит
        push_box(dst, b"mdcv", |mdcv| {
            // G (0.170, 0.797), B (0.131, 0.046), R (0.708, 0.292), D65 (0.3127, 0.3290)
            for coord in [8500_u16, 39850, 6550, 2300, 35400, 14600, 15635, 16450] {
                mdcv.extend_from_slice(&coord.to_be_bytes());
            }
            mdcv.extend_from_slice(&max_lum_ten_thousandths.to_be_bytes());
            mdcv.extend_from_slice(&min_lum_ten_thousandths.to_be_bytes());
        });
        push_box(dst, b"clli", |clli| {
            clli.extend_from_slice(&hdr_peak_nits.max(100).to_be_bytes());
            clli.extend_from_slice(&400_u16.to_be_bytes());
        });
    }
}
