//! Переключатели A/B видеопути и предел шагов, которые читают владельцы состояния шагов и кодера (сессия video 11a).
//!
//! Значения приходят из конфига потока (`video_path_ab`, `video_steps`) один раз при создании сессии показа. Сам
//! конфиг сюда не тянется: шаги и кодер зависят от этого маленького типа с понятными именами, а не от формы JSON-секции.
//!
//! Переключатели «ждать картинку кодера», «когда показывать картинку кодера» и «предел шагов за пробуждение как
//! оборот кольца» удалены: после перехода на пробуждение по событиям у каждого осталось одно правильное поведение
//! (см. `image_reservation`, `deferred_present`, `step_budget`).

use crate::config::{EncoderImageCount, EncoderWritePolicy, PreviewScalePolicy, VideoPathAbConfig, VideoStepsConfig};

/// Действующие переключатели видеопути. `Default` — продуктовое поведение.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct VideoPathSwitches {
    /// Сколько картинок просить у поверхности кодера при подключении (читает точка подключения кодера).
    pub encoder_image_count: EncoderImageCount,
    /// Прямая запись ISP в картинку кодера или перенос (читают взвод видеопути, подключение кодера и решение маршрута).
    pub encoder_write: EncoderWritePolicy,
    /// Размер превью прямого шага (читает взвод видеопути).
    pub preview_scale: PreviewScalePolicy,
    /// Верхняя граница шагов видео за одно пробуждение потока (`video_steps.max_steps_per_wake`).
    pub max_steps_per_wake: usize,
}

impl Default for VideoPathSwitches {
    fn default() -> Self {
        Self::from_config(&VideoPathAbConfig::default(), &VideoStepsConfig::default())
    }
}

impl VideoPathSwitches {
    /// Из секций конфига.
    pub(in crate::vulkan_backend) fn from_config(ab: &VideoPathAbConfig, steps: &VideoStepsConfig) -> Self {
        Self {
            encoder_image_count: ab.encoder_image_count,
            encoder_write: ab.encoder_write,
            preview_scale: ab.preview_scale,
            max_steps_per_wake: usize::try_from(steps.max_steps_per_wake).unwrap_or(usize::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_follow_the_config_sections_and_the_step_cap_is_the_configured_one() {
        let defaults = VideoPathSwitches::default();
        assert_eq!(defaults.max_steps_per_wake, 8);
        assert_eq!(defaults.encoder_write, EncoderWritePolicy::Direct);
        let capped = VideoPathSwitches::from_config(
            &VideoPathAbConfig::default(),
            &VideoStepsConfig {
                max_steps_per_wake: 2,
                ..VideoStepsConfig::default()
            },
        );
        assert_eq!(
            capped.max_steps_per_wake, 2,
            "граница шагов приходит из секции video_steps"
        );
    }
}
