//! Секция `video_steps` конфига потока рендера: шаги видео и их пробуждения (FixB2 #16, сессия video 11a).
//!
//! Взведённый видеопуть обрабатывает кадры камеры сам, независимо от того, рисует ли поток экран. Пока показа нет
//! (пауза Activity при живой surface), поток не просыпается на vsync, и очередь `EveryFrame` переполнилась бы:
//! кадры файла пропали бы. Поэтому при взведённом пути поток ждёт ящик не дольше этого срока и прогоняет шаги.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Наибольший допустимый срок ожидания, мс: больше двух периодов 60 Гц очередь `EveryFrame` (2 ячейки) уже не вмещает.
pub const MAX_VIDEO_STEP_INTERVAL_WITHOUT_DISPLAY_MS: u32 = 33;

/// Границы опроса завершения GPU, мкс: чаще 100 мкс поток крутился бы вхолостую, реже 8 мс отдача кодеру отстаёт на
/// полпериода кадра 60 Гц.
pub const GPU_POLL_INTERVAL_US_RANGE: std::ops::RangeInclusive<u32> = 100..=8_000;

/// Границы числа шагов за пробуждение: хотя бы один, иначе видео стоит; больше 32 — экран и команды голодали бы.
pub const STEPS_PER_WAKE_RANGE: std::ops::RangeInclusive<u32> = 1..=32;

/// Наибольший бюджет ожидания экрана на тике, мс: больше половины периода 60 Гц поток видео стоял бы заметно.
pub const MAX_DISPLAY_ACQUIRE_BUDGET_MS: u32 = 8;

/// Шаги видео без показа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoStepsConfig {
    /// Через сколько мс поток просыпается без показа, пока видеопуть взведён. 8 — полпериода кадра 60 Гц: кадр
    /// камеры ждёт обработки не дольше половины периода, а очередь из двух ячеек не переполняется.
    pub step_interval_without_display_ms: u32,
    /// Как часто, мкс, поток проверяет завершение работы GPU, пока видеопуть ждёт её (шаг в полёте, отложенный показ
    /// кодеру, закрытие кодера). Проверка — один `vkGetFenceStatus`, не ожидание: поток спит между проверками. 1000 мкс
    /// = кадр файла уходит кодеру в пределах 1 мс после готовности GPU (ожидатель fence-fd в отдельном потоке дал бы
    /// событие вместо опроса, но потребовал бы пересоздания fence шагов с экспортом).
    pub gpu_poll_interval_us: u32,
    /// Верхняя граница шагов видео за одно пробуждение. Шаг идёт, пока в очереди есть кадр, свободен слот GPU и есть
    /// картинка кодера; граница лишь не даёт отставшему видео занять поток надолго (экран и команды не голодают).
    pub max_steps_per_wake: u32,
    /// Сколько мс поток видео готов ждать экран (свободный слот кольца и картинку swapchain) на тике, пока видеопуть
    /// взведён. Дольше нельзя: пока поток стоит в acquire, кадры камеры не обрабатываются и не уходят кодеру. Не
    /// дождался за этот срок — кадр экрана пропускается (учтён `ticks_skipped_screen_busy`), файл не страдает.
    pub display_acquire_budget_ms: u32,
}

impl Default for VideoStepsConfig {
    fn default() -> Self {
        Self {
            step_interval_without_display_ms: 8,
            gpu_poll_interval_us: 1_000,
            max_steps_per_wake: 8,
            display_acquire_budget_ms: 2,
        }
    }
}

impl VideoStepsConfig {
    /// Срок ожидания без показа как `Duration`.
    pub fn step_interval_without_display(&self) -> Duration {
        Duration::from_millis(u64::from(self.step_interval_without_display_ms))
    }

    /// Период опроса завершения GPU как `Duration`.
    pub fn gpu_poll_interval(&self) -> Duration {
        Duration::from_micros(u64::from(self.gpu_poll_interval_us))
    }

    /// Бюджет ожидания экрана на тике при взведённом видеопути как `Duration`.
    pub fn display_acquire_budget(&self) -> Duration {
        Duration::from_millis(u64::from(self.display_acquire_budget_ms))
    }

    /// Проверяет числа секции.
    pub fn validate(&self) -> Result<(), VideoStepsConfigError> {
        if !GPU_POLL_INTERVAL_US_RANGE.contains(&self.gpu_poll_interval_us) {
            return Err(VideoStepsConfigError::GpuPollIntervalOutOfRange {
                value: self.gpu_poll_interval_us,
            });
        }
        if !STEPS_PER_WAKE_RANGE.contains(&self.max_steps_per_wake) {
            return Err(VideoStepsConfigError::StepsPerWakeOutOfRange {
                value: self.max_steps_per_wake,
            });
        }
        if self.display_acquire_budget_ms > MAX_DISPLAY_ACQUIRE_BUDGET_MS {
            return Err(VideoStepsConfigError::DisplayAcquireBudgetOutOfRange {
                value: self.display_acquire_budget_ms,
            });
        }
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
    /// Период опроса GPU вне [`GPU_POLL_INTERVAL_US_RANGE`].
    #[error("video_steps.gpu_poll_interval_us = {value}: нужно от 100 до 8000")]
    GpuPollIntervalOutOfRange { value: u32 },
    /// Число шагов за пробуждение вне [`STEPS_PER_WAKE_RANGE`].
    #[error("video_steps.max_steps_per_wake = {value}: нужно от 1 до 32")]
    StepsPerWakeOutOfRange { value: u32 },
    /// Бюджет ожидания экрана больше [`MAX_DISPLAY_ACQUIRE_BUDGET_MS`].
    #[error("video_steps.display_acquire_budget_ms = {value}: нужно от 0 до {MAX_DISPLAY_ACQUIRE_BUDGET_MS}")]
    DisplayAcquireBudgetOutOfRange { value: u32 },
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
                ..VideoStepsConfig::default()
            };
            assert_eq!(
                config.validate(),
                Err(VideoStepsConfigError::StepIntervalOutOfRange { value })
            );
        }
    }

    #[test]
    fn gpu_poll_and_steps_per_wake_are_bounded_and_named_in_the_error() {
        let defaults = VideoStepsConfig::default();
        assert_eq!(defaults.gpu_poll_interval(), Duration::from_millis(1));
        for value in [99, 8_001] {
            let config = VideoStepsConfig {
                gpu_poll_interval_us: value,
                ..defaults
            };
            assert_eq!(
                config.validate(),
                Err(VideoStepsConfigError::GpuPollIntervalOutOfRange { value })
            );
        }
        for value in [0, 33] {
            let config = VideoStepsConfig {
                max_steps_per_wake: value,
                ..defaults
            };
            assert_eq!(
                config.validate(),
                Err(VideoStepsConfigError::StepsPerWakeOutOfRange { value })
            );
        }
    }

    #[test]
    fn display_acquire_budget_is_short_by_default_and_bounded() {
        let defaults = VideoStepsConfig::default();
        assert_eq!(defaults.display_acquire_budget(), Duration::from_millis(2));
        let zero = VideoStepsConfig {
            display_acquire_budget_ms: 0,
            ..defaults
        };
        assert_eq!(zero.validate(), Ok(()), "ноль — не ждать экран вовсе — допустим");
        let too_long = VideoStepsConfig {
            display_acquire_budget_ms: MAX_DISPLAY_ACQUIRE_BUDGET_MS + 1,
            ..defaults
        };
        assert_eq!(
            too_long.validate(),
            Err(VideoStepsConfigError::DisplayAcquireBudgetOutOfRange {
                value: MAX_DISPLAY_ACQUIRE_BUDGET_MS + 1
            })
        );
    }

    #[test]
    fn section_reads_from_json_keeps_defaults_and_rejects_unknown_keys() {
        let empty: VideoStepsConfig = serde_json::from_str("{}").expect("пустая секция");
        assert_eq!(empty, VideoStepsConfig::default());
        assert!(serde_json::from_str::<VideoStepsConfig>(r#"{"step_interval": 4}"#).is_err());
    }
}
