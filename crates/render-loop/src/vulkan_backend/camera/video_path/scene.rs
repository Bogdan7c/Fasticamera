//! Видеопуть на границе RAW-сцены (sim-04): намерения для стабилизатора, которым пользуется сессия.
//!
//! Состояние границы живёт в сессии (`scene_boundary`), а не здесь; видеопуть лишь передаёт стабилизатору, что
//! делать, и сообщает, есть ли он вообще: без стабилизатора сбрасывать нечего, и владельца в событии сцены нет.

use super::state::VideoPathController;
use crate::vulkan_backend::camera::video_stabilization::GyroSamplesJournaling;

/// Что стало со стабилизатором при сбросе на границе сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StabilizerSceneReset {
    /// Долгая память дрейфа начата заново.
    Done,
    /// Стабилизатора нет (путь без него или снят с взвода): сбрасывать нечего.
    NoStabilizer,
}

impl VideoPathController {
    /// Начало сцены: долгая память стабилизатора начинается заново (кадры его очереди остаются).
    pub(in crate::vulkan_backend::camera) fn reset_stabilizer_drift_memory(&mut self) -> StabilizerSceneReset {
        match self.armed_mut().and_then(|armed| armed.stabilizer.as_mut()) {
            Some(stabilizer) => {
                stabilizer.reset_drift_memory();
                StabilizerSceneReset::Done
            }
            None => StabilizerSceneReset::NoStabilizer,
        }
    }

    /// Кто хранит сырые отсчёты гироскопа: журнал или файлы сцены (E80). Без стабилизатора отсчётов никто не читает.
    pub(in crate::vulkan_backend::camera) fn set_gyro_samples_journaling(&mut self, journaling: GyroSamplesJournaling) {
        if let Some(stabilizer) = self.armed_mut().and_then(|armed| armed.stabilizer.as_mut()) {
            stabilizer.set_gyro_samples_journaling(journaling);
        }
    }
}
