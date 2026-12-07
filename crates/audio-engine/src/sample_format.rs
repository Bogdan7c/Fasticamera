//! Форматы PCM и конвертация без выделения памяти на горячем потоке.

use serde::{Deserialize, Serialize};
use shell_contract::audio_capture::AudioSampleEncoding;

/// Формат PCM на входе или выходе [`crate::AudioDspProcessor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PcmSampleFormat {
    /// Знаковый 16-бит little-endian.
    I16Le,
    /// Упакованный знаковый 24-бит little-endian (3 байта на отсчёт).
    I24PackedLe,
    /// Знаковый 32-бит little-endian.
    I32Le,
    /// 32-бит с плавающей точкой little-endian (`[-1.0, 1.0]`).
    F32Le,
}

impl PcmSampleFormat {
    /// Размер одного отсчёта (одного канала) в байтах.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::I16Le => 2,
            Self::I24PackedLe => 3,
            Self::I32Le | Self::F32Le => 4,
        }
    }
}

impl From<AudioSampleEncoding> for PcmSampleFormat {
    fn from(encoding: AudioSampleEncoding) -> Self {
        match encoding {
            AudioSampleEncoding::Pcm16Le => Self::I16Le,
            AudioSampleEncoding::Pcm24PackedLe => Self::I24PackedLe,
            AudioSampleEncoding::PcmFloatLe => Self::F32Le,
        }
    }
}

/// Переводит сырые PCM-байты в `f32` `[-1.0, 1.0]` в заранее выделенный срез без аллокаций.
///
/// Возвращает количество записанных `f32`-отсчётов (по всем каналам).
pub fn decode_to_f32(format: PcmSampleFormat, input_bytes: &[u8], out_f32: &mut [f32]) -> usize {
    let bps = format.bytes_per_sample();
    let available = input_bytes.len() / bps;
    let count = available.min(out_f32.len());
    match format {
        PcmSampleFormat::I16Le => {
            for (dst, chunk) in out_f32[..count].iter_mut().zip(input_bytes.chunks_exact(2)) {
                let raw = i16::from_le_bytes([chunk[0], chunk[1]]);
                *dst = f32::from(raw) * (1.0 / 32_768.0);
            }
        }
        PcmSampleFormat::I24PackedLe => {
            for (dst, chunk) in out_f32[..count].iter_mut().zip(input_bytes.chunks_exact(3)) {
                // Расширение знака из 24 бит в 32-битное целое.
                let signed =
                    ((i32::from(chunk[2]) << 24) | (i32::from(chunk[1]) << 16) | (i32::from(chunk[0]) << 8)) >> 8;
                *dst = (signed as f32) * (1.0 / 8_388_608.0);
            }
        }
        PcmSampleFormat::I32Le => {
            for (dst, chunk) in out_f32[..count].iter_mut().zip(input_bytes.chunks_exact(4)) {
                let raw = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                *dst = (raw as f32) * (1.0 / 2_147_483_648.0);
            }
        }
        PcmSampleFormat::F32Le => {
            for (dst, chunk) in out_f32[..count].iter_mut().zip(input_bytes.chunks_exact(4)) {
                let sample = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                *dst = if sample.is_finite() { sample } else { 0.0 };
            }
        }
    }
    count
}

/// Кодирует `f32`-отсчёты в упакованный `PCM 16-bit LE` без аллокаций.
///
/// Возвращает количество записанных байт и признак обнаруженного жёсткого клиппинга до зажатия.
pub fn encode_from_f32_i16(samples: &[f32], out_bytes: &mut [u8]) -> (usize, bool) {
    let count = samples.len().min(out_bytes.len() / 2);
    let mut clipped = false;
    for (sample, dst) in samples[..count].iter().zip(out_bytes.chunks_exact_mut(2)) {
        let s = if sample.is_finite() { *sample } else { 0.0 };
        if s.abs() > 1.0 {
            clipped = true;
        }
        let scaled = (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
        dst.copy_from_slice(&scaled.to_le_bytes());
    }
    (count * 2, clipped)
}

/// Кодирует `f32`-отсчёты в упакованный `PCM 24-bit LE` (3 байта на отсчёт) без аллокаций.
///
/// Возвращает количество записанных байт и признак обнаруженного клиппинга до зажатия.
pub fn encode_from_f32_i24_packed(samples: &[f32], out_bytes: &mut [u8]) -> (usize, bool) {
    let count = samples.len().min(out_bytes.len() / 3);
    let mut clipped = false;
    for (sample, dst) in samples[..count].iter().zip(out_bytes.chunks_exact_mut(3)) {
        let s = if sample.is_finite() { *sample } else { 0.0 };
        if s.abs() > 1.0 {
            clipped = true;
        }
        let scaled = (s * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
        let bytes = scaled.to_le_bytes();
        dst[0] = bytes[0];
        dst[1] = bytes[1];
        dst[2] = bytes[2];
    }
    (count * 3, clipped)
}
