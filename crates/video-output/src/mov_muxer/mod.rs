//! Чистый Rust ISOBMFF/QuickTime-муксер `.mov` / `.mp4` (видео H.264/HEVC + аудио LPCM 16/24-bit или AAC-LC).

mod atoms;
mod audio_atoms;
mod bitstream;

use std::io::{Seek, SeekFrom, Write};

use video_contract::{ContainerFormat, PcmBitDepth, SegmentPolicy, VideoCodec, VideoColorProfile};

use self::atoms::{MovAtomsError, VideoTrackSummary, build_ftyp, build_moov_box};
pub use self::audio_atoms::build_aac_lc_audio_specific_config;
use self::audio_atoms::{AudioTrackPayload, AudioTrackSummary};
use self::bitstream::annex_b_to_length_prefixed;
use crate::ports::{
    ContainerCheckpoint, ContainerSinkError, ContainerTrackId, ContainerTrackKind, EncodedPacket, VideoContainerSink,
};

/// Ошибка муксера [`QuickTimeMovMuxer`].
#[derive(Debug, thiserror::Error)]
pub enum MovMuxerError {
    #[error("ошибка ввода-вывода при записи контейнера: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Atoms(#[from] MovAtomsError),
    #[error(transparent)]
    Sink(#[from] ContainerSinkError),
    #[error("недопустимый размер PCM-чанка: {bytes} байт не кратно {frame_bytes} байтам на аудиокадр")]
    UnalignedAudioChunk { bytes: usize, frame_bytes: usize },
    #[error("метод записи аудио не совместим с кодеком дорожки: ожидается {expected}")]
    IncompatibleAudioMethod { expected: &'static str },
    #[error("некорректный AAC-пакет: sample_count={sample_count}, payload_bytes={bytes}")]
    InvalidAacPacket { sample_count: u32, bytes: usize },
}

/// Видеосэмпл, который муксер на самом деле положил в `mdat`.
///
/// Размер в файле может отличаться от размера пакета кодера: Annex-B со стартовыми кодами по 3 байта
/// переводится в длины по 4 байта (+1 байт на каждый NAL), а с кодами по 4 байта размер не меняется.
/// Журнал «чёрного ящика» пишет размер ИЗ ФАЙЛА: по нему инструмент на ПК сверяет пакеты файла
/// с журналом один к одному.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrittenVideoSample {
    /// Размер сэмпла в файле, байт (то же число, что в таблице `stsz`).
    pub size_bytes: u32,
}

/// Параметры видеодорожки контейнера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovVideoTrackConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub orientation_hint_degrees: u16,
    pub color: VideoColorProfile,
    pub hdr_peak_nits: u16,
}

/// Аудиокодек для [`QuickTimeMovMuxer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovAudioCodec {
    /// Несжатый LPCM (`I16Le` / `I24PackedLe`), только для `.mov`.
    Lpcm { bit_depth: PcmBitDepth },
    /// Сжатый AAC-LC (`mp4a` + `esds`), поддерживается в `.mp4` и `.mov`.
    AacLc {
        bitrate_bps: u32,
        /// Начальная задержка кодера (обычно 1024 семпла), компенсируемая через `edts`/`elst`.
        priming_samples: u32,
    },
}

/// Параметры аудиодорожки контейнера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovAudioTrackConfig {
    pub codec: MovAudioCodec,
    pub sample_rate_hz: u32,
    pub channel_count: u8,
}

impl MovAudioTrackConfig {
    /// Создаёт конфиг несжатой LPCM-дорожки (для `.mov`).
    pub const fn lpcm(sample_rate_hz: u32, channel_count: u8, bit_depth: PcmBitDepth) -> Self {
        Self {
            codec: MovAudioCodec::Lpcm { bit_depth },
            sample_rate_hz,
            channel_count,
        }
    }

    /// Создаёт конфиг сжатой AAC-LC дорожки (для `.mp4` и `.mov`).
    pub const fn aac_lc(sample_rate_hz: u32, channel_count: u8, bitrate_bps: u32, priming_samples: u32) -> Self {
        Self {
            codec: MovAudioCodec::AacLc {
                bitrate_bps,
                priming_samples,
            },
            sample_rate_hz,
            channel_count,
        }
    }
}

/// Полная конфигурация [`QuickTimeMovMuxer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovMuxerConfig {
    pub container: ContainerFormat,
    pub video: MovVideoTrackConfig,
    pub audio: Option<MovAudioTrackConfig>,
    pub segment_policy: SegmentPolicy,
}

/// Потоковый ISOBMFF/QuickTime муксер `.mov` / `.mp4` (пишет `mdat` на лету, `moov` в `finalize()`).
pub struct QuickTimeMovMuxer<W: Write + Seek + Send> {
    writer: W,
    config: MovMuxerConfig,
    mdat_header_offset: u64,
    cursor_offset: u64,
    video_track_id: Option<ContainerTrackId>,
    audio_track_id: Option<ContainerTrackId>,
    video_csd: Vec<u8>,
    video_last_pts_us: Option<i64>,
    video_deltas_us: Vec<u32>,
    video_sizes: Vec<u32>,
    video_offsets: Vec<u64>,
    video_keyframes_1based: Vec<u32>,
    audio_asc: Vec<u8>,
    audio_total_frames: u64,
    audio_last_pts_us: Option<i64>,
    audio_offsets: Vec<u64>,
    audio_chunk_frame_counts: Vec<u32>,
    audio_packet_sizes: Vec<u32>,
    fragments_flushed: u64,
    finalized: bool,
    aborted: bool,
}

impl<W: Write + Seek + Send> QuickTimeMovMuxer<W> {
    /// Создаёт новый контейнер (`.mov` или `.mp4`) и записывает `ftyp` + 64-битный заголовок `mdat`.
    pub fn create(mut writer: W, config: MovMuxerConfig) -> Result<Self, MovMuxerError> {
        if let Some(audio) = config.audio {
            if audio.sample_rate_hz == 0 || !matches!(audio.channel_count, 1 | 2) {
                return Err(MovAtomsError::InvalidTrackParams(format!(
                    "некорректная аудиодорожка: rate={} ch={}",
                    audio.sample_rate_hz, audio.channel_count
                ))
                .into());
            }
            if config.container == ContainerFormat::Mp4 && matches!(audio.codec, MovAudioCodec::Lpcm { .. }) {
                return Err(MovAtomsError::InvalidTrackParams(
                    "контейнер .mp4 не поддерживает несжатый LPCM; выберите .mov или AAC-LC".to_owned(),
                )
                .into());
            }
        }
        let ftyp = build_ftyp(config.container)?;
        writer.write_all(&ftyp)?;
        let mdat_header_offset = ftyp.len() as u64;
        // Резервируем 16 байт под extended 64-bit `mdat` (size = 1 + "mdat" + u64 largesize):
        // файлы > 4 ГиБ не потребуют сдвига уже записанных смещений.
        let mut mdat_header = [0_u8; 16];
        mdat_header[0..4].copy_from_slice(&1_u32.to_be_bytes());
        mdat_header[4..8].copy_from_slice(b"mdat");
        writer.write_all(&mdat_header)?;
        let cursor_offset = mdat_header_offset + 16;

        Ok(Self {
            writer,
            config,
            mdat_header_offset,
            cursor_offset,
            video_track_id: None,
            audio_track_id: None,
            video_csd: Vec::new(),
            video_last_pts_us: None,
            video_deltas_us: Vec::new(),
            video_sizes: Vec::new(),
            video_offsets: Vec::new(),
            video_keyframes_1based: Vec::new(),
            audio_asc: Vec::new(),
            audio_total_frames: 0,
            audio_last_pts_us: None,
            audio_offsets: Vec::new(),
            audio_chunk_frame_counts: Vec::new(),
            audio_packet_sizes: Vec::new(),
            fragments_flushed: 0,
            finalized: false,
            aborted: false,
        })
    }

    /// Передаёт конфигурацию видеокодека (`csd-0` / `csd-1` в Annex-B или AVCC/HVCC).
    pub fn set_video_codec_config(&mut self, csd_bytes: &[u8]) {
        if !csd_bytes.is_empty() {
            self.video_csd.extend_from_slice(csd_bytes);
        }
    }

    /// Передаёт MPEG-4 `AudioSpecificConfig` (`csd-0`) для AAC-LC аудиодорожки.
    pub fn set_audio_codec_config(&mut self, asc_bytes: &[u8]) {
        if !asc_bytes.is_empty() {
            self.audio_asc = asc_bytes.to_vec();
        }
    }

    /// Записывает видеокадр (конвертирует Annex-B в 4-байтовый length-prefixed формат) в `mdat`.
    ///
    /// Возвращает то, что легло в файл: размер сэмпла после перевода может отличаться от `payload.len()`
    /// (см. [`WrittenVideoSample`]).
    pub fn write_video_frame(
        &mut self,
        pts_us: i64,
        is_keyframe: bool,
        payload: &[u8],
    ) -> Result<WrittenVideoSample, MovMuxerError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized.into());
        }
        let track = self.video_track_id.unwrap_or(ContainerTrackId(0));
        if let Some(prev) = self.video_last_pts_us {
            if pts_us <= prev {
                return Err(ContainerSinkError::NonMonotonicPts {
                    track,
                    pts_us,
                    last_pts_us: prev,
                }
                .into());
            }
            let delta = u32::try_from((pts_us - prev).max(1)).unwrap_or(u32::MAX);
            self.video_deltas_us.push(delta);
        }
        self.video_last_pts_us = Some(pts_us);

        let framed = annex_b_to_length_prefixed(payload);
        let size = u32::try_from(framed.len()).unwrap_or(u32::MAX);
        self.writer.write_all(&framed)?;

        let offset = self.cursor_offset;
        self.cursor_offset = self.cursor_offset.saturating_add(u64::from(size));
        self.video_offsets.push(offset);
        self.video_sizes.push(size);
        let sample_index_1based = self.video_sizes.len() as u32;
        if is_keyframe || sample_index_1based == 1 {
            self.video_keyframes_1based.push(sample_index_1based);
        }
        Ok(WrittenVideoSample { size_bytes: size })
    }

    /// Записывает чанк несжатого LPCM (`I16Le` или `I24PackedLe`) в `mdat`.
    pub fn write_audio_pcm_chunk(&mut self, pts_us: i64, pcm_le_bytes: &[u8]) -> Result<u64, MovMuxerError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized.into());
        }
        let Some(audio_cfg) = self.config.audio else {
            return Err(ContainerSinkError::UnknownTrack(ContainerTrackId(1)).into());
        };
        let MovAudioCodec::Lpcm { bit_depth } = audio_cfg.codec else {
            return Err(MovMuxerError::IncompatibleAudioMethod {
                expected: "AAC-LC (write_audio_aac_packet)",
            });
        };
        if pcm_le_bytes.is_empty() {
            return Ok(0);
        }
        self.advance_audio_pts(pts_us)?;

        let bytes_per_frame = usize::from(audio_cfg.channel_count) * usize::from(bit_depth.bits() / 8);
        if bytes_per_frame == 0 || !pcm_le_bytes.len().is_multiple_of(bytes_per_frame) {
            return Err(MovMuxerError::UnalignedAudioChunk {
                bytes: pcm_le_bytes.len(),
                frame_bytes: bytes_per_frame,
            });
        }
        let frames_in_chunk = (pcm_le_bytes.len() / bytes_per_frame) as u32;
        self.writer.write_all(pcm_le_bytes)?;
        self.audio_offsets.push(self.cursor_offset);
        self.audio_chunk_frame_counts.push(frames_in_chunk);
        self.cursor_offset = self.cursor_offset.saturating_add(pcm_le_bytes.len() as u64);
        self.audio_total_frames = self.audio_total_frames.saturating_add(u64::from(frames_in_chunk));
        Ok(u64::from(frames_in_chunk))
    }

    /// Записывает один raw AAC-LC Access Unit (без ADTS-заголовка) в `mdat`.
    pub fn write_audio_aac_packet(
        &mut self,
        pts_us: i64,
        sample_count: u32,
        payload: &[u8],
    ) -> Result<u64, MovMuxerError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized.into());
        }
        let Some(audio_cfg) = self.config.audio else {
            return Err(ContainerSinkError::UnknownTrack(ContainerTrackId(1)).into());
        };
        if !matches!(audio_cfg.codec, MovAudioCodec::AacLc { .. }) {
            return Err(MovMuxerError::IncompatibleAudioMethod {
                expected: "LPCM (write_audio_pcm_chunk)",
            });
        }
        if sample_count == 0 || payload.is_empty() {
            return Err(MovMuxerError::InvalidAacPacket {
                sample_count,
                bytes: payload.len(),
            });
        }
        self.advance_audio_pts(pts_us)?;

        let packet_bytes = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        self.writer.write_all(payload)?;
        self.audio_offsets.push(self.cursor_offset);
        self.audio_chunk_frame_counts.push(sample_count);
        self.audio_packet_sizes.push(packet_bytes);
        self.cursor_offset = self.cursor_offset.saturating_add(u64::from(packet_bytes));
        self.audio_total_frames = self.audio_total_frames.saturating_add(u64::from(sample_count));
        Ok(u64::from(sample_count))
    }

    fn advance_audio_pts(&mut self, pts_us: i64) -> Result<(), MovMuxerError> {
        let track = self.audio_track_id.unwrap_or(ContainerTrackId(1));
        if let Some(prev) = self.audio_last_pts_us
            && pts_us <= prev
        {
            return Err(ContainerSinkError::NonMonotonicPts {
                track,
                pts_us,
                last_pts_us: prev,
            }
            .into());
        }
        self.audio_last_pts_us = Some(pts_us);
        Ok(())
    }

    /// Закрывает `mdat` и записывает итоговый `moov`, возвращая итоговый размер файла в байтах.
    pub fn finish(&mut self) -> Result<u64, MovMuxerError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized.into());
        }
        let default_delta_us = self
            .video_deltas_us
            .last()
            .copied()
            .unwrap_or_else(|| 1_000_000 / self.config.video.fps.max(1));
        if self.video_deltas_us.len() < self.video_sizes.len() {
            self.video_deltas_us.push(default_delta_us);
        }
        let total_video_duration_us: u64 = self.video_deltas_us.iter().map(|&d| u64::from(d)).sum();

        let video_summary = VideoTrackSummary {
            codec: self.config.video.codec,
            width: self.config.video.width,
            height: self.config.video.height,
            orientation_hint_degrees: self.config.video.orientation_hint_degrees,
            color: self.config.video.color,
            hdr_peak_nits: self.config.video.hdr_peak_nits,
            csd_annex_b: &self.video_csd,
            total_duration_us: total_video_duration_us,
            sample_deltas_us: &self.video_deltas_us,
            sample_sizes: &self.video_sizes,
            keyframe_indices_1based: &self.video_keyframes_1based,
            chunk_offsets: &self.video_offsets,
        };
        let audio_summary = self.config.audio.filter(|_| self.audio_total_frames > 0).map(|cfg| {
            let payload = match cfg.codec {
                MovAudioCodec::Lpcm { bit_depth } => AudioTrackPayload::Lpcm {
                    bit_depth,
                    chunk_frame_counts: &self.audio_chunk_frame_counts,
                },
                MovAudioCodec::AacLc {
                    bitrate_bps,
                    priming_samples,
                } => AudioTrackPayload::AacLc {
                    bitrate_bps,
                    priming_samples,
                    audio_specific_config: &self.audio_asc,
                    packet_sample_counts: &self.audio_chunk_frame_counts,
                    packet_sizes: &self.audio_packet_sizes,
                },
            };
            AudioTrackSummary {
                sample_rate_hz: cfg.sample_rate_hz,
                channel_count: cfg.channel_count,
                total_frames: self.audio_total_frames,
                chunk_offsets: &self.audio_offsets,
                payload,
            }
        });

        let moov = build_moov_box(self.config.container, &video_summary, audio_summary.as_ref())?;
        let mdat_size = self.cursor_offset.saturating_sub(self.mdat_header_offset);
        self.writer.write_all(&moov)?;
        let total_file_bytes = self.cursor_offset.saturating_add(moov.len() as u64);

        // Записываем фактический 64-битный размер `mdat` по смещению `mdat_header_offset + 8`.
        self.writer.seek(SeekFrom::Start(self.mdat_header_offset + 8))?;
        self.writer.write_all(&mdat_size.to_be_bytes())?;
        self.writer.flush()?;

        self.finalized = true;
        Ok(total_file_bytes)
    }

    /// Сколько видеокадров записано.
    pub fn video_frames_written(&self) -> u64 {
        self.video_sizes.len() as u64
    }

    /// Сколько аудиокадров (семплов на канал) записано.
    pub const fn audio_frames_written(&self) -> u64 {
        self.audio_total_frames
    }

    /// Текущий размер записанного контейнера (позиция курсора `mdat`), байт.
    pub const fn bytes_written(&self) -> u64 {
        self.cursor_offset
    }
}

impl<W: Write + Seek + Send> VideoContainerSink for QuickTimeMovMuxer<W> {
    fn container_format(&self) -> ContainerFormat {
        self.config.container
    }

    fn segment_policy(&self) -> SegmentPolicy {
        self.config.segment_policy
    }

    fn add_track(&mut self, kind: ContainerTrackKind) -> Result<ContainerTrackId, ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        match kind {
            ContainerTrackKind::Video => {
                let id = ContainerTrackId(0);
                self.video_track_id = Some(id);
                Ok(id)
            }
            ContainerTrackKind::Audio => {
                let id = ContainerTrackId(1);
                self.audio_track_id = Some(id);
                Ok(id)
            }
            ContainerTrackKind::Metadata => Ok(ContainerTrackId(2)),
        }
    }

    fn write_sample(&mut self, packet: &EncodedPacket) -> Result<(), ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        if Some(packet.track) == self.video_track_id {
            self.write_video_frame(packet.pts_us, packet.is_keyframe, &packet.payload)
                // Контракт `VideoContainerSink` размер сэмпла не возвращает: он нужен только журналу сессии записи.
                .map(|_written_sample| ())
                .map_err(|err| match err {
                    MovMuxerError::Sink(s) => s,
                    other => ContainerSinkError::IoFailed {
                        reason: other.to_string(),
                    },
                })
        } else if Some(packet.track) == self.audio_track_id {
            self.write_audio_pcm_chunk(packet.pts_us, &packet.payload)
                .map(|_| ())
                .map_err(|err| match err {
                    MovMuxerError::Sink(s) => s,
                    other => ContainerSinkError::IoFailed {
                        reason: other.to_string(),
                    },
                })
        } else {
            Err(ContainerSinkError::UnknownTrack(packet.track))
        }
    }

    fn flush_fragment(&mut self) -> Result<u64, ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        self.writer
            .flush()
            .map_err(|e| ContainerSinkError::IoFailed { reason: e.to_string() })?;
        self.fragments_flushed += 1;
        Ok(self.fragments_flushed)
    }

    fn flush_checkpoint(&mut self) -> Result<ContainerCheckpoint, ContainerSinkError> {
        let fragments_flushed = self.flush_fragment()?;
        let segment_limit_reached = match self.config.segment_policy {
            SegmentPolicy::SingleFile => false,
            SegmentPolicy::SplitBySizeBytes { max_bytes } => self.cursor_offset >= max_bytes.as_bytes(),
        };
        Ok(ContainerCheckpoint {
            fragments_flushed,
            bytes_written: self.cursor_offset,
            segment_limit_reached,
        })
    }

    fn finalize(&mut self) -> Result<u64, ContainerSinkError> {
        self.finish().map_err(|err| match err {
            MovMuxerError::Sink(s) => s,
            other => ContainerSinkError::IoFailed {
                reason: other.to_string(),
            },
        })
    }

    fn abort(&mut self) {
        // При обрыве USB OTG flush() может повиснуть или вызвать повторную EIO — только помечаем отмену.
        self.aborted = true;
    }
}

#[cfg(test)]
#[path = "written_sample_tests.rs"]
mod written_sample_tests;
