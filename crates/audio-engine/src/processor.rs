//! Главный процессор DSP `audio-engine`: потоковая обработка чанка без аллокаций.

use thiserror::Error;
use video_contract::{
    AudioChannelLayout, AudioDspSettings, AudioGainDb, AudioLevelSnapshot, AudioLimiterToggle, AudioPipelineMode,
    WindFilterHpf,
};

use crate::biquad_hpf::WindHighPassFilter;
use crate::gain_limiter::{SmoothGain, SoftLimiter};
use crate::level_meter::{AtomicAudioLevelMeter, measure_chunk_levels};
use crate::sample_format::{PcmSampleFormat, decode_to_f32, encode_from_f32_i16, encode_from_f32_i24_packed};
use crate::timestamp::AudioClockPolicy;

/// Ошибка конфигурации [`AudioDspProcessor`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioProcessorError {
    /// Неподдерживаемая частота дискретизации.
    #[error("недопустимая частота дискретизации {0} Гц")]
    InvalidSampleRate(u32),
    /// Недопустимое число каналов входа (поддерживается `1` или `2`).
    #[error("поддерживается 1 или 2 входных канала, получено {0}")]
    UnsupportedInputChannels(u8),
    /// Выбран неподдерживаемый выходной формат упаковки.
    #[error("выходной формат должен быть PCM 16-bit или 24-bit, получено {0:?}")]
    UnsupportedOutputFormat(PcmSampleFormat),
    /// Нулевая ёмкость рабочего буфера.
    #[error("максимальное число кадров на вызов должно быть больше 0")]
    ZeroMaxFrames,
}

/// Конфигурация DSP-процессора при создании сессии аудиозаписи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioDspConfig {
    pub sample_rate_hz: u32,
    pub input_channels: u8,
    pub pipeline: AudioPipelineMode,
    pub dsp: AudioDspSettings,
    pub input_format: PcmSampleFormat,
    pub output_format: PcmSampleFormat,
    pub clock_policy: AudioClockPolicy,
    /// Длительность начального заглушения нулями (чтобы звук старта не попал в микрофон), мс.
    pub initial_mute_ms: u32,
    /// Максимальное число аудиокадров в одном чанке без аллокаций.
    pub max_frames_per_chunk: usize,
}

/// Сведения о реально обработанном чанке звука.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessedAudioChunk {
    /// Количество выходных аудиокадров (семплов на канал).
    pub frames: usize,
    /// Записано байт в выходной срез `out_bytes`.
    pub bytes_written: usize,
    /// Был ли чанк полностью приглушён стартовым окном тишины.
    pub muted_by_startup_guard: bool,
    /// Метка времени PTS с учётом сдвига часов и паузы, мкс.
    pub pts_us: i64,
    /// Замер уровней этого чанка (`VA5`).
    pub levels: AudioLevelSnapshot,
}

/// Потоковый процессор звука (`f32`, 0 аллокаций в `process_chunk`).
pub struct AudioDspProcessor {
    sample_rate_hz: u32,
    input_channels: usize,
    output_channels: AudioChannelLayout,
    pipeline: AudioPipelineMode,
    input_format: PcmSampleFormat,
    output_format: PcmSampleFormat,
    clock_policy: AudioClockPolicy,
    hpf: WindHighPassFilter,
    gain: SmoothGain,
    limiter: SoftLimiter,
    scratch: Vec<f32>,
    route_scratch: Vec<f32>,
    mute_frames_remaining: u64,
}

impl AudioDspProcessor {
    /// Создаёт процессор и заранее выделяет буферы под `max_frames_per_chunk`.
    pub fn new(config: AudioDspConfig) -> Result<Self, AudioProcessorError> {
        if config.sample_rate_hz == 0 {
            return Err(AudioProcessorError::InvalidSampleRate(config.sample_rate_hz));
        }
        if !matches!(config.input_channels, 1 | 2) {
            return Err(AudioProcessorError::UnsupportedInputChannels(config.input_channels));
        }
        if !matches!(
            config.output_format,
            PcmSampleFormat::I16Le | PcmSampleFormat::I24PackedLe
        ) {
            return Err(AudioProcessorError::UnsupportedOutputFormat(config.output_format));
        }
        if config.max_frames_per_chunk == 0 {
            return Err(AudioProcessorError::ZeroMaxFrames);
        }

        let max_samples = config.max_frames_per_chunk.saturating_mul(2);
        let mute_frames_remaining = (u64::from(config.sample_rate_hz) * u64::from(config.initial_mute_ms)) / 1_000;

        Ok(Self {
            sample_rate_hz: config.sample_rate_hz,
            input_channels: usize::from(config.input_channels),
            output_channels: config.dsp.channels,
            pipeline: config.pipeline,
            input_format: config.input_format,
            output_format: config.output_format,
            clock_policy: config.clock_policy,
            hpf: WindHighPassFilter::new(config.sample_rate_hz, config.dsp.wind_hpf),
            gain: SmoothGain::new(config.sample_rate_hz, config.dsp.gain_db),
            limiter: SoftLimiter::new(config.sample_rate_hz, config.dsp.limiter),
            scratch: vec![0.0_f32; max_samples],
            route_scratch: vec![0.0_f32; max_samples],
            mute_frames_remaining,
        })
    }

    /// Частота дискретизации, Гц.
    pub const fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    /// Выходное число каналов (`1` или `2`).
    pub const fn output_channel_count(&self) -> u8 {
        self.output_channels.channel_count()
    }

    /// Максимальное число входных/выходных кадров, помещающихся за один проход без разбиения.
    pub fn max_frames_per_chunk(&self) -> usize {
        self.scratch.len() / 2
    }

    /// Обновляет ручное усиление на лету (применяется в режиме `OwnDsp`).
    pub fn set_gain_db(&mut self, gain: AudioGainDb) {
        self.gain.set_gain(gain);
    }

    /// Обновляет частоту среза фильтра ветра на лету.
    pub fn set_wind_hpf(&mut self, hpf: WindFilterHpf) {
        self.hpf.set_mode(hpf);
    }

    /// Обновляет режим защитного лимитера на лету.
    pub fn set_limiter(&mut self, limiter: AudioLimiterToggle) {
        self.limiter.set_enabled(limiter);
    }

    /// Обрабатывает один аудиочанк без аллокаций и при наличии `meter` обновляет `VA5`.
    ///
    /// Если входной срез превышает `max_frames_per_chunk`, лишний хвост отсекается до
    /// вместимости выходного среза (вызывающий код может вызывать по блокам).
    pub fn process_chunk(
        &mut self,
        input_bytes: &[u8],
        raw_boottime_ns: i64,
        total_paused_offset_ns: i64,
        out_bytes: &mut [u8],
        meter: Option<&AtomicAudioLevelMeter>,
    ) -> ProcessedAudioChunk {
        let in_frame_bytes = self.input_format.bytes_per_sample() * self.input_channels;
        let out_channels = usize::from(self.output_channel_count());
        let out_frame_bytes = self.output_format.bytes_per_sample() * out_channels;
        let max_out_frames = out_bytes.len() / out_frame_bytes;
        let available_in_frames = input_bytes.len() / in_frame_bytes;
        let frames = available_in_frames.min(self.max_frames_per_chunk()).min(max_out_frames);

        let pts_us = self.clock_policy.chunk_pts_us(raw_boottime_ns, total_paused_offset_ns);
        if frames == 0 {
            return ProcessedAudioChunk {
                frames: 0,
                bytes_written: 0,
                muted_by_startup_guard: false,
                pts_us,
                levels: AudioLevelSnapshot::SILENCE,
            };
        }

        let in_byte_len = frames * in_frame_bytes;
        let in_sample_len = frames * self.input_channels;
        let decoded = decode_to_f32(
            self.input_format,
            &input_bytes[..in_byte_len],
            &mut self.scratch[..in_sample_len],
        );
        let work = &mut self.scratch[..decoded];

        // В «Вендорской» системе (CAMCORDER) Qualcomm уже применил шумодав/АРУ: двойной DSP не накладываем.
        if matches!(self.pipeline, AudioPipelineMode::OwnDsp) {
            self.hpf.process_in_place(work, self.input_channels);
            self.gain.process_in_place(work, self.input_channels);
            self.limiter.process_in_place(work, self.input_channels);
        }

        let out_sample_len = frames * out_channels;
        route_channels(
            work,
            self.input_channels,
            out_channels,
            &mut self.route_scratch[..out_sample_len],
        );
        let routed = &mut self.route_scratch[..out_sample_len];

        let muted_by_startup_guard = if self.mute_frames_remaining > 0 {
            let mute_now = usize::try_from(self.mute_frames_remaining)
                .unwrap_or(usize::MAX)
                .min(frames);
            routed[..mute_now * out_channels].fill(0.0);
            self.mute_frames_remaining -= mute_now as u64;
            mute_now == frames
        } else {
            false
        };

        let (bytes_written, clipped_on_encode) = match self.output_format {
            PcmSampleFormat::I16Le => encode_from_f32_i16(routed, out_bytes),
            PcmSampleFormat::I24PackedLe => encode_from_f32_i24_packed(routed, out_bytes),
            _ => (0, false),
        };
        let levels = measure_chunk_levels(routed, out_channels, clipped_on_encode);
        if let Some(m) = meter {
            m.publish(levels);
        }

        ProcessedAudioChunk {
            frames,
            bytes_written,
            muted_by_startup_guard,
            pts_us,
            levels,
        }
    }
}

fn route_channels(src: &[f32], in_channels: usize, out_channels: usize, dst: &mut [f32]) {
    if in_channels == out_channels {
        let len = src.len().min(dst.len());
        dst[..len].copy_from_slice(&src[..len]);
        return;
    }
    if in_channels == 2 && out_channels == 1 {
        for (out, frame) in dst.iter_mut().zip(src.chunks_exact(2)) {
            *out = 0.5 * (frame[0] + frame[1]);
        }
        return;
    }
    if in_channels == 1 && out_channels == 2 {
        for (frame, &sample) in dst.chunks_exact_mut(2).zip(src.iter()) {
            frame[0] = sample;
            frame[1] = sample;
        }
    }
}
