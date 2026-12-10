//! Мелкие чистые помощники взвода видеопути: сравнение цепочек, чтение режима потока, отказ команды камере.
//! Вынесены из [`super::arming`], чтобы тот остался владельцем состояния взвода, а не свалкой функций.

use camera_contract::stream::StreamMode;
use camera_core::{CameraState, CameraStatus};
use render_loop::viewfinder::VideoArmSpec;

use super::arming::VideoArmFailure;

/// Одна и та же цепочка рендера с точностью до ориентации «верха» ролика: поворот телефона цепочку не пересобирает.
pub(super) fn same_chain_ignoring_orientation(armed: &VideoArmSpec, wanted: &VideoArmSpec) -> bool {
    armed == wanted || armed.differs_only_in_orientation_hint_from(wanted)
}

/// Текущий режим потока камеры (если она идёт потоком).
pub(super) fn streaming_mode(status: &CameraStatus) -> Option<StreamMode> {
    match &status.state {
        CameraState::Streaming { stream } => Some(StreamMode {
            raw_format: stream.stream.raw_format,
            readout: stream.stream.readout,
            frame_rate: stream.stream.frame_rate,
        }),
        _ => None,
    }
}

/// Совпадают ли кадрирование и частота (формат RAW взвод не меняет).
pub(super) fn same_readout_and_rate(current: StreamMode, wanted: StreamMode) -> bool {
    current.readout == wanted.readout && current.frame_rate == wanted.frame_rate
}

pub(super) fn camera_rejected(command: &'static str, error: &camera_core::command::CommandRejected) -> VideoArmFailure {
    VideoArmFailure::CameraCommandRejected {
        command,
        detail: error.to_string(),
    }
}
