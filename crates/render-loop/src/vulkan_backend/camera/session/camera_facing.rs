//! Сторона камеры кадра для видеопути (sim-04d, пункт 7): ОДИН ответ сессии на вопрос «фронтальная или задняя».
//!
//! Раньше три места `video_steps.rs` и стабилизатор решали это каждое по-своему, а стабилизатор — литералом
//! `camera == "1"`. На этом телефоне фронталка и есть «1», на другом это не так. Теперь отвечает каталог объективов
//! (он знает сторону каждой камеры), а запасной ответ — один, в [`VideoPathController::fallback_facing`].

use camera_contract::ids::{CameraId, LensFacing};

use super::super::video_path::state::VideoPathController;
use super::CameraSession;

impl CameraSession {
    /// Сторона камеры `camera`: по каталогу объективов текущего кадрирования; если каталога нет (фиксированное
    /// кадрирование, стенды без каталога) или камеры в нём нет — запасной ответ по идентификатору.
    pub(super) fn facing_of_camera(&self, camera: &CameraId) -> LensFacing {
        self.settings
            .crop
            .facing_of(camera)
            .unwrap_or_else(|| VideoPathController::fallback_facing(camera.as_str()))
    }
}
