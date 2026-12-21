//! Индекс звуковой дорожки сцены: блоки по порядку, их форматы и места, где перед ними была дыра.

use std::time::Duration;

use raw_series::scene::{AudioBlock, AudioFormat, AudioLine, SceneAudio, SceneReadError};

/// Блок звука в дорожке.
#[derive(Debug, Clone, Copy)]
pub(super) struct TrackBlock {
    pub(super) block: AudioBlock,
    pub(super) format: AudioFormat,
    /// Перед блоком рекордер назвал потерю: разрыв заполняется тишиной, даже короче допуска дрожания.
    pub(super) follows_gap: bool,
}

/// Дорожка: индекс в памяти, байты читаются по блоку.
#[derive(Debug)]
pub(super) struct AudioTrack {
    pub(super) audio: SceneAudio,
    pub(super) blocks: Vec<TrackBlock>,
}

impl AudioTrack {
    pub(super) fn load(audio: SceneAudio) -> Result<Self, SceneReadError> {
        let mut blocks = Vec::new();
        let mut format = None;
        let mut follows_gap = false;
        for line in audio.lines() {
            match line? {
                AudioLine::Opened { format: opened } => format = Some(opened),
                AudioLine::Gap(_) => follows_gap = true,
                // Писатель всегда объявляет формат до первого блока; блок без формата играть нечем.
                AudioLine::Block(block) => {
                    if let Some(format) = format {
                        blocks.push(TrackBlock {
                            block,
                            format,
                            follows_gap: std::mem::take(&mut follows_gap),
                        });
                    }
                }
            }
        }
        Ok(Self { audio, blocks })
    }

    /// Номер первого блока не раньше `scene_ns`.
    pub(super) fn first_at_or_after(&self, scene_ns: i64) -> usize {
        self.blocks
            .partition_point(|block| block.block.time.as_nanos() < scene_ns)
    }

    /// Формат, который играет с `scene_ns`; за концом дорожки — последний.
    pub(super) fn format_at(&self, scene_ns: i64) -> Option<AudioFormat> {
        let index = self.first_at_or_after(scene_ns).min(self.blocks.len().checked_sub(1)?);
        Some(self.blocks[index].format)
    }
}

/// Длительность `frames` звуковых кадров.
pub(super) fn duration_of(frames: u64, sample_rate_hz: u32) -> Duration {
    Duration::from_nanos(frames.saturating_mul(1_000_000_000) / u64::from(sample_rate_hz.max(1)))
}
