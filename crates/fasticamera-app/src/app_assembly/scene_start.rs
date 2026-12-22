//! Сборка RAW-сцены в общей сборке (перенесено из Android-модуля `scene_wiring`, sim-06).
//!
//! Логика сборки сцены живёт в `scene_platform` (тестируется на ПК). Здесь — связка с остальным приложением: какие
//! части оболочки и камеры уходят сцене. Текст конфига запуска приходит из [`AppLaunch`](super::AppLaunch), а не из
//! исполняющей среды процесса: у каждого собранного приложения свой.

use std::path::Path;
use std::sync::Arc;

use app_config::SettingsStore;
use denoise_model::DenoisePresetBank;
use shell_contract::motion::{GyroRequest, MotionSource};
use shell_contract::thermal::ThermalSource;
use shell_contract::time_source::SharedTimeSource;

use super::platform_parts::{SceneCameraPorts, SceneShellPorts};
use crate::app_directory::AppDirectory;
use crate::build_info::BuildInfo;
use crate::camera_service::CameraServices;
use crate::look_service::LookHandle;
use crate::runtime_config::RuntimeConfig;
use crate::scene_platform::{
    ConfigTextSource, PresetBankDenoiseMemory, SceneConfigInputs, SceneGyroSource, ScenePlatformParts,
    SceneStreamControl, SharedGyroSource, assemble_wiring, attach_camera_restart, scene_config_sources,
};
use crate::scene_recording::{SceneDenoiseMemorySource, SceneRecordingWiring};

/// Всё, что общая сборка отдаёт сборке сцены.
pub(super) struct SceneAssemblyInputs<'inputs> {
    pub config: &'inputs RuntimeConfig,
    pub app_directory: &'inputs AppDirectory,
    /// Дословный текст конфига запуска (`None` — конфиг собран не из текста).
    pub launch_config_text: Option<&'inputs str>,
    pub shell: SceneShellPorts,
    /// Тепло для журнала сцены — та же служба оболочки, что у маршрутизатора.
    pub thermal: Arc<dyn ThermalSource>,
    /// Источник движения с общей подпиской гироскопа: тот же объект, что получил рендер.
    pub shared_gyro: Arc<SharedGyroSource>,
    pub gyro_request: GyroRequest,
    pub look: &'inputs LookHandle,
    /// Владелец настроек: снимок настроек сцены берётся у него (действующие, с закрепами), а не копией файла.
    pub settings_store: &'inputs SettingsStore,
    pub camera: &'inputs CameraServices,
    pub camera_ports: SceneCameraPorts,
    pub control: &'inputs Arc<SceneStreamControl>,
    /// Банк пресетов шумодава (тот же, что у рендера): из него считается память шумодава для разгона сцены.
    pub denoise_presets: &'inputs DenoisePresetBank,
    /// Часы приложения: метки и таймер записи сцены.
    pub time: SharedTimeSource,
}

/// Подключает перезапуск потока к движку камеры и собирает службу сцены.
pub(super) fn assemble_scene_wiring(inputs: SceneAssemblyInputs<'_>) -> Option<SceneRecordingWiring> {
    let SceneAssemblyInputs {
        config,
        app_directory,
        launch_config_text,
        shell,
        thermal,
        shared_gyro,
        gyro_request,
        look,
        settings_store,
        camera,
        camera_ports,
        control,
        denoise_presets,
        time,
    } = inputs;
    let denoise_memory = match PresetBankDenoiseMemory::from_bank(denoise_presets) {
        Ok(memory) => Arc::new(memory) as Arc<dyn SceneDenoiseMemorySource>,
        Err(error) => {
            // Битый предел накопления в вшитом пресете: разгон не вычислить, а выдуманный разгон сцене не нужен.
            tracing::error!(target: "fasticamera::scene_platform", %error, "память шумодава не посчитана: запись сцен отключена");
            return None;
        }
    };
    attach_camera_restart(control, camera.running().ok().map(|running| running.handle().clone()));
    let parts = ScenePlatformParts {
        motion: Arc::clone(&shared_gyro) as Arc<dyn MotionSource>,
        scene_gyro: shared_gyro as Arc<dyn SceneGyroSource>,
        gyro_request,
        platform_sensors: shell.sensors,
        audio_capture: shell.audio_capture,
        thermal,
        camera_descriptions: camera_ports.descriptions,
        full_result_copy: camera_ports.full_result_copy,
        config_sources: config_sources(config, launch_config_text, app_directory.path(), look, settings_store),
        denoise_memory,
        time,
    };
    assemble_wiring(config.raw_scene(), control, parts)
}

/// Что сцена сохраняет о конфигурации: действующие настройки, конфиг запуска, вид, версии и профили устройства,
/// которые применяет приложение. Сборка списка — в `scene_platform`.
fn config_sources(
    config: &RuntimeConfig,
    launch_config_text: Option<&str>,
    app_directory: &Path,
    look: &LookHandle,
    settings_store: &SettingsStore,
) -> Vec<ConfigTextSource> {
    scene_config_sources(SceneConfigInputs {
        settings_store,
        launch_config_text,
        look,
        presets_file: app_directory.join(&config.look_presets().file_name),
        build: &BuildInfo::current(),
        device: config.device(),
    })
}
