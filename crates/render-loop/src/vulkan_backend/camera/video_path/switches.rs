//! Переключатели A/B видеопути, которые читают владельцы состояния шагов и кодера (сессия video 11a).
//!
//! Значения приходят из конфига потока (`video_path_ab`) один раз при создании сессии показа. Сам конфиг сюда не
//! тянется: шаги и кодер зависят от этого маленького типа с понятными именами, а не от формы JSON-секции.

use crate::config::{
    EncoderImageCount, EncoderImageWait, EncoderPresentTiming, EncoderWritePolicy, PreviewScalePolicy,
    StepBudgetPolicy, VideoPathAbConfig,
};

/// Действующие переключатели видеопути. `Default` — продуктовое поведение (то, что было до переключателей).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct VideoPathSwitches {
    /// Ждать ли освобождения картинки кодера перед шагом (`image_reservation`).
    pub image_wait: EncoderImageWait,
    /// Когда показывать картинку кодера (`deferred_present`).
    pub encoder_present: EncoderPresentTiming,
    /// Предел шагов за пробуждение (`step_budget`).
    pub step_budget: StepBudgetPolicy,
    /// Сколько картинок просить у поверхности кодера при подключении (читает точка подключения кодера).
    pub encoder_image_count: EncoderImageCount,
    /// Прямая запись ISP в картинку кодера или перенос (читают взвод видеопути, подключение кодера и решение маршрута).
    pub encoder_write: EncoderWritePolicy,
    /// Размер превью прямого шага (читает взвод видеопути).
    pub preview_scale: PreviewScalePolicy,
}

impl VideoPathSwitches {
    /// Из секции конфига.
    pub(in crate::vulkan_backend) fn from_config(config: &VideoPathAbConfig) -> Self {
        Self {
            image_wait: config.encoder_image_wait,
            encoder_present: config.encoder_present,
            step_budget: config.step_budget,
            encoder_image_count: config.encoder_image_count,
            encoder_write: config.encoder_write,
            preview_scale: config.preview_scale,
        }
    }

    /// Сколько шагов видео за пробуждение разрешено при «родном» пределе кольца `ring_limit`.
    pub(in crate::vulkan_backend) fn step_budget_for_wake(self, ring_limit: usize) -> usize {
        match self.step_budget {
            StepBudgetPolicy::OneRingTurnPerWake => ring_limit,
            StepBudgetPolicy::Unlimited => usize::MAX,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_ring_limit_and_unlimited_removes_it() {
        assert_eq!(VideoPathSwitches::default().step_budget_for_wake(3), 3);
        let unlimited = VideoPathSwitches::from_config(&VideoPathAbConfig {
            step_budget: StepBudgetPolicy::Unlimited,
            ..VideoPathAbConfig::default()
        });
        assert_eq!(unlimited.step_budget_for_wake(3), usize::MAX);
        assert_eq!(
            unlimited.image_wait,
            EncoderImageWait::WaitOneWake,
            "остальные ручки не тронуты"
        );
    }

    /// Очередь из десяти кадров, которая не иссякает: сколько шагов выполнит цикл за ОДНО пробуждение при каждом пределе.
    fn steps_drained_from_ten_frames(switches: VideoPathSwitches, ring_limit: usize) -> (usize, usize) {
        use crate::vulkan_backend::camera::video_path::step_budget::{StepLoop, run_within_budget};
        let mut queue = 10_usize;
        let executed = run_within_budget(switches.step_budget_for_wake(ring_limit), || {
            queue -= 1;
            if queue == 0 { StepLoop::Done } else { StepLoop::Next }
        });
        (executed, queue)
    }

    #[test]
    fn the_budget_switch_decides_how_many_queued_frames_one_wake_drains() {
        // Продукт: оборот кольца (3), остальное ждёт следующего пробуждения.
        assert_eq!(steps_drained_from_ten_frames(VideoPathSwitches::default(), 3), (3, 7));
        // `Unlimited`: пробуждение выгребает всю очередь, предела нет.
        let unlimited = VideoPathSwitches {
            step_budget: StepBudgetPolicy::Unlimited,
            ..VideoPathSwitches::default()
        };
        assert_eq!(steps_drained_from_ten_frames(unlimited, 3), (10, 0));
    }
}
