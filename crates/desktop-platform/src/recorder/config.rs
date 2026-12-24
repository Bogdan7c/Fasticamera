//! Настройки кодера ПК: файл `crates/desktop-platform/config/recorder.json` (или свой, названный при запуске).
//!
//! Отдельный файл, а не секция `desktop.json`: тот — конфиг приложения в формате телефона (его разбирает тот же
//! `RuntimeConfig`, что на телефоне, и он целиком уходит в журнал), а кодер есть только у ПК.

use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

/// Сколько кадров сверх задержки самого кодера обязан держать запас `packet_lead_frames`: ещё один кадр нужен, чтобы
/// увидеть, где кончился предыдущий (начало следующего), и один на округление.
const LEAD_ABOVE_ASYNC_DEPTH: u32 = 2;
/// AAC-кодер `ffmpeg` отдаёт пакеты пачками по 4096 отсчётов входа плюс сам держит кадр и задержку: порог меньше
/// этого в пошаговом прогоне ждал бы пакет, для которого ещё не подали вход.
const MIN_AUDIO_LEAD_SAMPLES: u32 = 8192;

/// Чем сжимать видео. Запасной `vulkan` включается только настройкой, сам собой не включается.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VideoEncoderChoice {
    /// `hevc_vaapi` / `h264_vaapi` на узле видеокарты `device`.
    Vaapi {
        /// Узел DRM, например `/dev/dri/renderD128`.
        device: String,
    },
    /// `hevc_vulkan` / `h264_vulkan` на видеокарте номер (или имени) `device`.
    Vulkan {
        /// Как `ffmpeg` называет видеокарту Vulkan: номер или часть имени.
        device: String,
    },
}

/// Настройки кодера ПК.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRecorderConfig {
    /// Программа `ffmpeg`: имя из `PATH` или полный путь.
    pub ffmpeg_program: String,
    /// Чем сжимать видео.
    pub video_encoder: VideoEncoderChoice,
    /// Сколько кадров кодер обрабатывает одновременно (`-async_depth`).
    pub encoder_async_depth: NonZeroU32,
    /// Сколько буферов кадра рендер держит у приёмника. Замер: запись кадра 4K P010 в трубу разово замирает до
    /// 94 мс — это пять-шесть кадров при 60 к/с.
    pub frame_buffers: NonZeroU32,
    /// Сколько настоящего времени рендер ждёт свободный буфер в пошаговом прогоне (в живом темпе он пропускает кадр).
    pub buffer_wait_ms: NonZeroU32,
    /// Пошаговый прогон: пакет `n` отдаётся приложению не раньше, чем приняты `n + packet_lead_frames` кадров.
    /// Обязано быть больше задержки кодера, иначе ожидание пакета никогда не кончится.
    pub packet_lead_frames: NonZeroU32,
    /// То же для звука: пакет `n` — не раньше, чем кодеру AAC отданы `n * 1024 + lead` отсчётов.
    pub audio_packet_lead_samples: NonZeroU32,
    /// Задержка AAC-кодера `ffmpeg`, отсчётов (измерена щелчком: 1024).
    pub aac_priming_samples: NonZeroU32,
    /// Разрыв или наезд меток звука больше этого заполняется тишиной или обрезается.
    pub audio_gap_tolerance_ms: NonZeroU32,
    /// Сколько настоящего времени ждать очередной пакет от `ffmpeg` и его завершение.
    pub packet_wait_ms: NonZeroU32,
    /// Сколько кадров подать на пробу кодера при первом открытии формата.
    pub probe_frames: NonZeroU32,
    /// Размер трубы в `ffmpeg`, байт (больше умолчания ядра — меньше переключений на кадре в десятки мегабайт).
    pub pipe_bytes: NonZeroU32,
}

/// Настройки кодера не читаются или противоречат друг другу.
#[derive(Debug, thiserror::Error)]
pub enum RecorderConfigError {
    /// Файл не читается.
    #[error("настройки кодера {path} не читаются: {source}")]
    Read {
        /// Путь.
        path: String,
        /// Причина.
        source: std::io::Error,
    },
    /// Файл не разбирается.
    #[error("настройки кодера не разобраны: {0}")]
    Parse(#[from] serde_json::Error),
    /// Значения недопустимы.
    #[error("настройки кодера отвергнуты: {0}")]
    Invalid(String),
}

impl DesktopRecorderConfig {
    /// Читает и проверяет файл настроек.
    pub fn load(path: &Path) -> Result<Self, RecorderConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| RecorderConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_json(&text)
    }

    /// Разбирает и проверяет настройки из текста.
    pub fn from_json(text: &str) -> Result<Self, RecorderConfigError> {
        let config: Self = serde_json::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Проверяет значения, которые поодиночке допустимы, а вместе — нет.
    pub fn validate(&self) -> Result<(), RecorderConfigError> {
        let invalid = |reason: String| Err(RecorderConfigError::Invalid(reason));
        if self.ffmpeg_program.trim().is_empty() {
            return invalid("ffmpeg_program пуст".to_owned());
        }
        let shortest_lead = self.encoder_async_depth.get().saturating_add(LEAD_ABOVE_ASYNC_DEPTH);
        if self.packet_lead_frames.get() < shortest_lead {
            return invalid(format!(
                "packet_lead_frames {} меньше {shortest_lead} (encoder_async_depth + {LEAD_ABOVE_ASYNC_DEPTH}): \
                 пошаговый прогон ждал бы пакет, который кодер ещё не может отдать",
                self.packet_lead_frames
            ));
        }
        if self.audio_packet_lead_samples.get() < MIN_AUDIO_LEAD_SAMPLES {
            return invalid(format!(
                "audio_packet_lead_samples {} меньше {MIN_AUDIO_LEAD_SAMPLES}",
                self.audio_packet_lead_samples
            ));
        }
        Ok(())
    }

    /// Ожидание свободного буфера в пошаговом прогоне.
    pub(super) fn buffer_wait(&self) -> Duration {
        milliseconds(self.buffer_wait_ms)
    }

    /// Ожидание пакета и конца процесса.
    pub(super) fn packet_wait(&self) -> Duration {
        milliseconds(self.packet_wait_ms)
    }

    /// Допуск разрыва меток звука, мкс.
    pub(super) fn audio_gap_tolerance_us(&self) -> i64 {
        i64::from(self.audio_gap_tolerance_ms.get()) * 1_000
    }
}

fn milliseconds(value: NonZeroU32) -> Duration {
    Duration::from_millis(u64::from(value.get()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: &str = include_str!("../../config/recorder.json");

    #[test]
    fn the_shipped_file_is_valid_and_uses_vaapi_on_the_render_node() {
        let config = DesktopRecorderConfig::from_json(SHIPPED).expect("файл настроек из репозитория годен");
        assert_eq!(
            config.video_encoder,
            VideoEncoderChoice::Vaapi {
                device: "/dev/dri/renderD128".to_owned()
            }
        );
        assert_eq!(config.frame_buffers.get(), 12);
    }

    #[test]
    fn leads_shorter_than_the_encoder_delay_and_unknown_keys_are_refused() {
        let refused = |from: &str, to: &str| {
            let text = SHIPPED.replace(from, to);
            assert_ne!(text, SHIPPED, "замена {from:?} не сработала");
            DesktopRecorderConfig::from_json(&text)
                .expect_err("настройки обязаны быть отвергнуты")
                .to_string()
        };
        assert!(refused("\"packet_lead_frames\": 8", "\"packet_lead_frames\": 3").contains("packet_lead_frames 3"));
        assert!(refused("16384", "4096").contains("audio_packet_lead_samples"));
        assert!(refused("\"probe_frames\"", "\"probe_frame\"").contains("probe_frame"));
        assert!(refused("\"ffmpeg_program\": \"ffmpeg\"", "\"ffmpeg_program\": \" \"").contains("пуст"));
    }
}
