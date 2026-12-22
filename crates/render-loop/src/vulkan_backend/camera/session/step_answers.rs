//! Учёт ответов GPU сессией камеры перед возвратом хода (пошаговый режим, только ПК; `sim-10`).

use super::CameraSession;
use crate::vulkan_backend::camera::pipelines::CameraPipelines;

impl CameraSession {
    /// Собирает всё, что GPU уже закончил: слоты шагов видео (в порядке отправки — см. `StepRing`), отложенные кадры
    /// кодера, видеофото. Новых кадров камеры не берёт. Вызывается после того, как очередь GPU опустела.
    pub(in crate::vulkan_backend) fn await_frame_answers(&mut self, pipelines: &mut CameraPipelines) {
        if self.video_path.is_armed() {
            self.collect_finished_steps(pipelines);
            self.present_finished_encoder_steps();
        }
        self.video_path.poll_still();
    }

    /// Номер кадра камеры на последнем принятом кадре экрана (`None` — кадра камеры на нём нет).
    pub(in crate::vulkan_backend) fn screen_shown_sequence(&self) -> Option<u64> {
        self.screen_shown_sequence
    }

    /// Пошаговый режим: итоги уже отправленных шагов учитываются ДО записи следующего шага того же пробуждения —
    /// вердикт кадра `k` действует с шага `k + 1` в каждом прогоне одинаково.
    pub(super) fn settle_steps_before_next(&mut self, pipelines: &mut CameraPipelines) {
        if shell_contract::turns::driven_by_steps() {
            self.collect_finished_steps(pipelines);
        }
    }
}
