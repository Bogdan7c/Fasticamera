//! Звук сцены: байты микрофона в `audio.pcm` и их индекс в `audio.jsonl`.
//!
//! Пишется то, что отдал микрофон, ДО обработки приложения: симулятор прогонит через неё тот же звук.
//! Индекс — последовательность строк: `opened` объявляет формат, дальше идут блоки `block`, дыра — `gap`.
//! Микрофон могли открыть заново (сменился источник) — тогда в файле ещё одна строка `opened`, и формат
//! следующих блоков уже её.

use serde::{Deserialize, Serialize};
use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};
use shell_contract::clock::BoottimeNanos;

use crate::sealed_json::Checksum;

/// В каком виде микрофон отдаёт звук.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub encoding: AudioSampleEncoding,
    pub sample_rate_hz: u32,
    pub channel_count: u8,
    /// Какой источник системы открылся на деле.
    pub backend: AudioActualBackend,
    /// Какой микрофон выбран на деле.
    pub source: AudioInputSource,
}

impl AudioFormat {
    /// Байт на один звуковой кадр (по отсчёту каждого канала).
    pub fn bytes_per_frame(&self) -> u64 {
        self.encoding.bytes_per_sample() as u64 * u64::from(self.channel_count)
    }
}

/// Откуда взято время блока.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTimeSource {
    /// Система назвала время этого места в потоке.
    Platform,
    /// Система время не дала: оно продолжено от прошлой отметки по частоте.
    Extrapolated,
}

/// Блок звука, как его отдал микрофон.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioBlock {
    /// Время первого звукового кадра блока на общей шкале (`CLOCK_BOOTTIME`).
    pub time: BoottimeNanos,
    pub time_source: AudioTimeSource,
    /// Звуковых кадров в блоке.
    pub frames: u32,
    /// Смещение блока в `audio.pcm`.
    pub offset: u64,
    pub length: u64,
    pub crc32c: Checksum,
}

/// Почему в звуке дыра.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AudioGapCause {
    /// Рекордер сцены не успел забрать блоки.
    RecorderOverflow,
    /// Микрофон перестал отдавать звук.
    CaptureFailed { message: String },
}

/// Дыра в звуке: между соседними блоками чего-то не хватает.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioGap {
    pub cause: AudioGapCause,
    /// Сколько звуковых кадров потеряно; `None` — неизвестно.
    pub lost_frames: Option<u64>,
}

/// Строка `audio.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum AudioLine {
    Opened { format: AudioFormat },
    Block(AudioBlock),
    Gap(AudioGap),
}

/// Итог по звуку (в манифесте сцены). Все нули — микрофон не писали.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrackSummary {
    /// Сколько раз микрофон открывали.
    pub openings: u64,
    pub blocks: u64,
    pub frames: u64,
    pub gaps: u64,
}

impl AudioTrackSummary {
    pub(crate) fn observe(&mut self, line: &AudioLine) {
        match line {
            AudioLine::Opened { .. } => self.openings += 1,
            AudioLine::Block(block) => {
                self.blocks += 1;
                self.frames += u64::from(block.frames);
            }
            AudioLine::Gap(_) => self.gaps += 1,
        }
    }
}
