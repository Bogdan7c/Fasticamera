//! Камера Android как часть платформы (sim-06): бэкенд Camera2 NDK с вторичной камерой для Dual-Cam.

use std::sync::Arc;

use camera_core::white::WhiteStart;

use crate::app_assembly::{
    CameraPlatform, CameraPlatformParts, CameraPlatformRequest, DualCameraSupport, SceneCameraPorts, SceneCameraSupport,
};

/// Камера Camera2 NDK. Менеджер Camera2 создаётся фабрикой уже на потоке камеры.
pub(super) struct AndroidCameraPlatform;

impl CameraPlatform for AndroidCameraPlatform {
    fn backend_parts(self: Box<Self>, request: CameraPlatformRequest<'_>) -> CameraPlatformParts {
        let CameraPlatformRequest {
            config,
            lens_shading,
            primary_frames,
            secondary_frames,
            time,
        } = request;
        let parts = camera_android::backend_factory_with_secondary(
            config.android.clone(),
            lens_shading,
            primary_frames,
            Some(secondary_frames),
            time,
        );
        CameraPlatformParts {
            factory: parts.factory,
            diagnostics: parts.diagnostics,
            cpu_access_probe: parts.cpu_access_probe,
            white_start: WhiteStart::AppLaunch,
            // Телефон пишет фронтальную камеру Dual-Cam во вторичный поток.
            dual_camera: DualCameraSupport::Wired,
            scene: SceneCameraSupport::Available(SceneCameraPorts {
                full_result_copy: Arc::new(parts.full_result_copy),
                descriptions: parts.description_source,
            }),
        }
    }
}
