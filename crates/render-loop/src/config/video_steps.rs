//! Секция `video_steps` конфига потока рендера: шаги видео без показа (FixB2 #16).
//!
//! Взведённый видеопуть обрабатывает кадры камеры сам, независимо от того, рисует ли поток экран. Пока показа нет
//! (пауза Activity при живой surface), поток не просыпается на vsync, и очередь `EveryFrame` переполнилась бы:
//! кадры файла пропали бы. Поэтому при взведённом пути поток ждёт ящик не дольше этого срока и прогоняет шаги.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Наибольший допустимый срок ожидания, мс: больше двух периодов 60 Гц очередь `EveryFrame` (2 ячейки) уже не вмещает.
pub const MAX_VIDEO_STEP_INTERVAL_WITHOUT_DISPLAY_MS: u32 = 33;

/// Шаги видео без показа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoStepsConfig {
    /// Через сколько мс поток просыпается без показа, пока видеопуть взведён. 8 — полпериода кадра 60 Гц: кадр
    /// камеры ждёт обработки не дольше половины периода, а очередь из двух ячеек не переполняется.
    pub step_interval_without_display_ms: u32,
}

impl Default for VideoStepsConfig {
    fn default() -> Self {
        Self {
            step_interval_without_display_ms: 8,
        }
    }
}

impl VideoStepsConfig {
    /// Срок ожидания без показа как `Duration`.
    pub fn step_interval_without_display(&self) -> Duration {
        Duration::from_millis(u64::from(self.step_interval_without_display_ms))
    }

    /// Проверяет числа секции.
    pub fn validate(&self) -> Result<(), VideoStepsConfigError> {
        let value = self.step_interval_without_display_ms;
        if value == 0 || value > MAX_VIDEO_STEP_INTERVAL_WITHOUT_DISPLAY_MS {
            return Err(VideoStepsConfigError::StepIntervalOutOfRange { value });
        }
        Ok(())
    }
}

/// Что не так в секции `video_steps`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VideoStepsConfigError {
    /// Срок должен быть от 1 мс до [`MAX_VIDEO_STEP_INTERVAL_WITHOUT_DISPLAY_MS`].
    #[error(
        "video_steps.step_interval_without_display_ms = {value}: нужно от 1 до {MAX_VIDEO_STEP_INTERVAL_WITHOUT_DISPLAY_MS}"
    )]
    StepIntervalOutOfRange { value: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_half_a_sixty_hertz_period_and_valid() {
        let config = VideoStepsConfig::default();
        assert_eq!(config.validate(), Ok(()));
        assert_eq!(config.step_interval_without_display(), Duration::from_millis(8));
    }

    #[test]
    fn out_of_range_interval_is_rejected_with_the_value() {
        for value in [0, MAX_VIDEO_STEP_INTERVAL_WITHOUT_DISPLAY_MS + 1] {
            let config = VideoStepsConfig {
                step_interval_without_display_ms: value,
            };
            assert_eq!(
                config.validate(),
                Err(VideoStepsConfigError::StepIntervalOutOfRange { value })
            );
        }
    }

    #[test]
    fn section_reads_from_json_keeps_defaults_and_rejects_unknown_keys() {
        let empty: VideoStepsConfig = serde_json::from_str("{}").expect("пустая секция");
        assert_eq!(empty, VideoStepsConfig::default());
        assert!(serde_json::from_str::<VideoStepsConfig>(r#"{"step_interval": 4}"#).is_err());
    }
}
