//! Почему из сцены нельзя сделать материал для подачи.

use camera_contract::ids::CameraId;
use scene_inputs::{SceneReadError, SceneStream};

/// Отказ открыть сцену как материал проигрывателя.
#[derive(Debug, thiserror::Error)]
pub enum MaterialError {
    /// Сцена не читается (нет каталога, повреждён манифест или сегмент).
    #[error("сцена не читается: {0}")]
    Scene(#[from] SceneReadError),
    /// Кадры сцены лежат не так, как умеет подача: только RAW10 целым буфером камеры.
    #[error("поток {stream}, камера {camera}: формат кадра не поддерживается ({reason})")]
    UnsupportedFrameFormat {
        stream: SceneStream,
        camera: CameraId,
        reason: String,
    },
    /// В сцене нет ни одного кадра основной камеры: играть нечего.
    #[error("в сцене нет ни одного кадра основной камеры")]
    NoFrames,
}
