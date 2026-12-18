//! Событие сброса памяти второй камеры (`Dual-Cam`) на границе RAW-сцены (sim-04, E99, FR87).
//!
//! Саму память сбрасывает координатор второй камеры (`dual_cam/scene_reset.rs`) перед её первым кадром сцены; здесь
//! итог превращается в событие для приложения (манифест сцены) и в запись журнала. Событие основной камеры вторую не
//! ждёт: первый кадр сцены второй камеры снят позже первого кадра основной и приходит, как правило, после её сброса.

use super::{CameraSession, LOG_TARGET};
use crate::viewfinder::{
    SceneMemoryOwner, SceneOwnerReset, SceneSecondaryResetEvent, VideoProbeCommandKind, VideoProbeCommandOutcome,
    VideoProbeCommandRecord,
};

impl CameraSession {
    /// Забирает сброс памяти второй камеры, сделанный после прошлого вызова (каждый выдаётся один раз): записывает его
    /// в журнал и возвращает запись для журнала команд. `None` — сброса не было.
    pub(super) fn collect_secondary_scene_reset(&mut self) -> Option<VideoProbeCommandRecord> {
        let done = self.dual_cam.take_finished_scene_reset()?;
        let Some(request) = self.scene.running_request() else {
            // Граница второй камеры отменяется вместе со сценой, так что сюда не попасть; если попали — сцены нет и
            // событие приложению не нужно, но молча это не глотаем.
            tracing::warn!(target: LOG_TARGET, "сброс памяти второй камеры без идущей сцены: событие отброшено");
            return None;
        };
        let owners = vec![SceneOwnerReset {
            owner: SceneMemoryOwner::SecondaryWhiteStabilizer,
            frame: done.frame,
        }];
        self.journal_scene_memory_resets(&owners);
        Some(VideoProbeCommandRecord {
            kind: VideoProbeCommandKind::SceneBoundary,
            outcome: VideoProbeCommandOutcome::SceneSecondaryMemoryReset(SceneSecondaryResetEvent {
                request,
                boundary_sensor_timestamp_ns: done.boundary_sensor_timestamp_ns,
                frame: done.frame,
                timing: done.timing,
                owners,
            }),
        })
    }
}
