//! Запуск движка камеры в общей сборке (перенесено из Android-сборки `shell_wiring`, sim-06).
//!
//! Платформа даёт только фабрику бэкенда и его части ([`CameraPlatform`]); движок, его ящики связи с рендером и
//! наблюдение за потоками кадров — одни на все платформы. Отказ камеры — не ошибка сборки: сервис камеры хранит
//! причину (`CameraServices::unavailable`), приложение живёт.

use std::sync::Arc;

use camera_contract::lens_shading::LensShadingCalibrations;
use shell_contract::time_source::SharedTimeSource;

use super::platform_parts::{CameraPlatform, CameraPlatformRequest, DualCameraSupport, SceneCameraSupport};
use crate::camera_config::CameraConfig;
use crate::camera_service::CameraServices;
use crate::camera_wiring::{CameraBackendParts, CameraLinks, start_camera_with_links};
use crate::raw_stream_wiring::{RawStreamCreation, observe_stream};

/// Камера и то, что она отдаёт RAW-сцене.
pub(super) struct StartedCamera {
    pub services: CameraServices,
    pub scene: SceneCameraSupport,
}

/// Поднимает поток камеры на бэкенде платформы. Менеджер камеры платформа создаёт уже на потоке камеры (фабрикой).
pub(super) fn start_camera(
    config: &CameraConfig,
    platform: Box<dyn CameraPlatform>,
    lens_shading: LensShadingCalibrations,
    raw_stream: &RawStreamCreation,
    secondary_raw_stream: &RawStreamCreation,
    mut links: CameraLinks,
    time: SharedTimeSource,
) -> StartedCamera {
    let parts = platform.backend_parts(CameraPlatformRequest {
        config,
        lens_shading,
        primary_frames: raw_stream.stream.producer(),
        secondary_frames: secondary_raw_stream.stream.producer(),
        time: Arc::clone(&time),
    });
    // Проба чтения процессором одна на оба потока: сценарий пробы смотрит на тот поток, что стримит.
    let secondary_probe = parts.cpu_access_probe.clone();
    links.white_start = parts.white_start;
    let services = start_camera_with_links(
        config,
        CameraBackendParts {
            factory: parts.factory,
            diagnostics: parts.diagnostics,
            raw_stream: observe_stream(raw_stream, parts.cpu_access_probe, Arc::clone(&time)),
        },
        links,
        Arc::clone(&time),
    );
    let services = match parts.dual_camera {
        DualCameraSupport::Wired => {
            services.with_secondary_raw_stream(observe_stream(secondary_raw_stream, secondary_probe, time))
        }
        // Второй камеры нет: вторичный поток остаётся без наблюдения, режимы двух камер отвечают «недоступно».
        DualCameraSupport::Absent => services,
    };
    StartedCamera {
        services,
        scene: parts.scene,
    }
}
