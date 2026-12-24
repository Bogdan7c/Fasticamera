//! Какой муксер пишет файл записи: одно решение для порта кодера и для заголовка журнала «чёрный ящик».
//!
//! Раньше это решали три локальные переменные в `ShellVideoEncoderPort::open`. Журналу нужно то же решение до
//! открытия кодера (заголовок пишется в начале записи), поэтому оно вынесено в чистую функцию: порт и журнал не
//! могут разойтись.

use frame_journal::record::MuxerBackend;
use shell_contract::video_recorder::SystemMuxerAvailability;
use video_contract::{AudioFormat, ContainerFormat, Mp4MuxerBackend};

/// Муксер файла записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMuxer {
    /// Системный `MediaMuxer` (путь Kotlin) — `.mp4` с `AAC`.
    SystemMp4,
    /// Rust-муксер `.mov` (звук `WAV/LPCM`).
    RustMov,
    /// Rust-муксер `.mp4` (`VD22`, `AAC-LC`).
    RustMp4,
}

impl FileMuxer {
    /// Решение по контейнеру профиля, формату звука, выбранному бэкенду `.mp4` и тому, есть ли системный муксер.
    /// Несжатый звук всегда даёт `.mov` на Rust-муксере, даже если контейнер профиля `.mp4`. Без системного муксера
    /// (настольная сборка) `.mp4` всегда собирает Rust-муксер.
    pub fn choose(
        container: ContainerFormat,
        audio_format: AudioFormat,
        mp4_muxer: Mp4MuxerBackend,
        system_muxer: SystemMuxerAvailability,
    ) -> Self {
        let is_mov = matches!(container, ContainerFormat::Mov) || matches!(audio_format, AudioFormat::WavLpcm { .. });
        if is_mov {
            Self::RustMov
        } else if matches!(mp4_muxer, Mp4MuxerBackend::RustIsomMuxer)
            || system_muxer == SystemMuxerAvailability::Unavailable
        {
            Self::RustMp4
        } else {
            Self::SystemMp4
        }
    }

    /// Пишет ли файл Rust-муксер (поток `fasticamera-video-mux`).
    pub fn is_rust(self) -> bool {
        !matches!(self, Self::SystemMp4)
    }

    /// Имя пути записи для журнала.
    pub fn journal_backend(self) -> MuxerBackend {
        match self {
            Self::SystemMp4 => MuxerBackend::SystemMp4,
            Self::RustMov => MuxerBackend::RustMov,
            Self::RustMp4 => MuxerBackend::RustMp4,
        }
    }
}

#[cfg(test)]
#[path = "muxer_choice_tests.rs"]
mod tests;
