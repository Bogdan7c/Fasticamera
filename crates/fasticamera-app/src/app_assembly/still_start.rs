//! Подключение настоящего снимка в общей сборке (перенесено из Android-модуля `still_android_wiring`, sim-06).
//!
//! Решений о съёмке здесь нет — их принимают `still_runtime` и `photo-output`. Платформенные службы (хранилище,
//! кодеры, звук затвора, уборка сирот) приходят готовыми от оболочки ([`StillShellPorts`]).
//!
//! Любая недостающая часть (рендер, камера, паспорт телефона) — не паника и не молчаливая подмена, а явный
//! запасной фейк с причиной (`CaptureMode::FakeFallback`): приложение живёт, экран работает, диагностика честно
//! говорит, что снимки в галерею не пишутся.

use std::sync::Arc;

use photo_output::service::PhotoFileFormats;
use shell_contract::time_source::SharedTimeSource;

use super::platform_parts::StillShellPorts;
use crate::camera_service::CameraServices;
use crate::flash_camera_port::CameraHandleFlashPort;
use crate::flash_still_relay::FlashStillRelay;
use crate::runtime_config::RuntimeConfig;
use crate::still_camera_catalog::{EngineCameraCatalog, HandleCatalogSource, software_description};
use crate::still_plan_settings::{StillPlanSettings, StillPlanSettingsSource};
use crate::still_render_port::StillRenderLink;
use crate::still_runtime::{StillAssembly, StillRuntimeDeps, start_still_or_fallback};
use crate::still_wall_clock::SystemWallClock;

/// Собирает снимок: настоящий, если есть всё нужное, иначе запасной фейк с причиной.
pub(super) fn assemble_still(
    config: &RuntimeConfig,
    ports: StillShellPorts,
    render: StillRenderLink,
    camera: &CameraServices,
    flash_relay: Arc<FlashStillRelay>,
    time: SharedTimeSource,
) -> StillAssembly {
    let prerequisites = gather_dependencies(config, ports, render, camera, flash_relay, time);
    start_still_or_fallback(config.photo(), config.camera_screen(), prerequisites)
}

/// Собирает зависимости службы или называет причину, по которой настоящий снимок невозможен.
fn gather_dependencies(
    config: &RuntimeConfig,
    ports: StillShellPorts,
    render: StillRenderLink,
    camera: &CameraServices,
    flash_relay: Arc<FlashStillRelay>,
    time: SharedTimeSource,
) -> Result<StillRuntimeDeps, String> {
    let render = match render {
        StillRenderLink::Live(port) => port,
        StillRenderLink::Unavailable { reason } => return Err(format!("рендер недоступен: {reason}")),
    };
    let running = camera
        .running()
        .map_err(|error| format!("камера недоступна: {}", error.reason))?;
    let device = config.device().identity().map_err(|error| error.to_string())?;
    let cameras = EngineCameraCatalog::new(
        Arc::new(HandleCatalogSource::new(running.handle().clone())),
        device,
        software_description(),
    );
    let StillShellPorts {
        store,
        heif,
        jpeg,
        shutter_sound,
        orphan_sweep,
    } = ports;
    Ok(StillRuntimeDeps {
        store,
        heif,
        jpeg,
        formats: Arc::new(PhotoFileFormats),
        clock: Arc::new(SystemWallClock::default()),
        cameras: Arc::new(cameras),
        render,
        shutter_sound,
        orphan_sweep,
        flash_camera: Arc::new(CameraHandleFlashPort::new(running.handle().clone())),
        flash_relay,
        time,
        // Умолчания равны прежнему поведению; коррекция виньетирования — из секции рендера. Значения пользователя
        // (сессия 16) подставляет владелец настроек через `StillAssembly::plan_settings`.
        plan_settings: StillPlanSettingsSource::new(StillPlanSettings::with_lens_shading_of(config.render())),
    })
}
