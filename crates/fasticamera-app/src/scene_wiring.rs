//! Сборка платформы RAW-сцены на телефоне (sim-04, P7b): берёт готовые куски `shell_wiring` и отдаёт
//! [`SceneRecordingWiring`]. Вся логика сборки — в `scene_platform` (она тестируется на ПК); здесь только то, что
//! знает про Android: оболочку, захват звука, бэкенд Camera2.

use std::path::Path;
use std::sync::Arc;

use android_shell::android::{AndroidAudioCaptureService, AndroidShellServices};
use app_config::SettingsStore;
use camera_android::{AndroidCameraDescriptionSource, FullResultCopySwitch};
use denoise_model::DenoisePresetBank;
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::motion::GyroRequest;
use shell_contract::raw_sensor::SceneSensorSource as PlatformSceneSensors;
use shell_contract::thermal::ThermalSource;

use crate::build_info::BuildInfo;
use crate::camera_service::CameraServices;
use crate::look_service::LookHandle;
use crate::runtime::process_runtime;
use crate::runtime_config::RuntimeConfig;
use crate::scene_platform::{
    ConfigTextSource, PresetBankDenoiseMemory, SceneConfigInputs, SceneGyroSource, ScenePlatformParts,
    SceneStreamControl, SharedGyroSource, assemble_wiring, attach_camera_restart, scene_config_sources,
};
use crate::scene_recording::{FullResultCopyPort, SceneDenoiseMemorySource, SceneRecordingWiring};

/// Что даёт сборка камеры сцене: переключатель копии полного ответа и источник описаний камер.
pub struct SceneCameraParts {
    pub full_result_copy: FullResultCopySwitch,
    pub description_source: Arc<AndroidCameraDescriptionSource>,
}

/// Всё, что `shell_wiring` отдаёт сборке сцены.
pub struct SceneWiringInputs<'a> {
    pub config: &'a RuntimeConfig,
    pub app_directory: &'a crate::app_directory::AppDirectory,
    pub services: &'a Arc<AndroidShellServices>,
    /// Источник движения с общей подпиской гироскопа: тот же объект, что получил рендер.
    pub shared_gyro: Arc<SharedGyroSource>,
    pub gyro_request: GyroRequest,
    pub look: &'a LookHandle,
    /// Владелец настроек: снимок настроек сцены берётся у него (действующие, с закрепами), а не копией файла.
    pub settings_store: &'a SettingsStore,
    pub camera: &'a CameraServices,
    pub camera_parts: SceneCameraParts,
    pub control: &'a Arc<SceneStreamControl>,
    /// Банк пресетов шумодава (тот же, что у рендера): из него считается память шумодава для разгона сцены.
    pub denoise_presets: &'a DenoisePresetBank,
}

/// Подключает перезапуск потока к движку камеры и собирает службу сцены.
pub fn assemble_scene_wiring(inputs: SceneWiringInputs<'_>) -> Option<SceneRecordingWiring> {
    let SceneWiringInputs {
        config,
        app_directory,
        services,
        shared_gyro,
        gyro_request,
        look,
        settings_store,
        camera,
        camera_parts,
        control,
        denoise_presets,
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
        motion: Arc::clone(&shared_gyro) as Arc<dyn shell_contract::motion::MotionSource>,
        scene_gyro: shared_gyro as Arc<dyn SceneGyroSource>,
        gyro_request,
        platform_sensors: Arc::clone(services) as Arc<dyn PlatformSceneSensors>,
        audio_capture: Some(Arc::new(AndroidAudioCaptureService::new(services)) as Arc<dyn AudioCaptureService>),
        thermal: Arc::clone(services) as Arc<dyn ThermalSource>,
        camera_descriptions: camera_parts.description_source,
        full_result_copy: Arc::new(camera_parts.full_result_copy) as Arc<dyn FullResultCopyPort>,
        config_sources: config_sources(config, app_directory.path(), look, settings_store),
        denoise_memory,
    };
    assemble_wiring(config.raw_scene(), control, parts)
}

/// Что сцена сохраняет о конфигурации: действующие настройки, конфиг запуска, вид, версии и профили устройства,
/// которые применяет приложение. Сборка списка — в `scene_platform` (тестируется на ПК); здесь только то, что берётся
/// из процесса Android.
fn config_sources(
    config: &RuntimeConfig,
    app_directory: &Path,
    look: &LookHandle,
    settings_store: &SettingsStore,
) -> Vec<ConfigTextSource> {
    let launch_config_text = process_runtime().launch_config_json();
    scene_config_sources(SceneConfigInputs {
        settings_store,
        launch_config_text,
        look,
        presets_file: app_directory.join(&config.look_presets().file_name),
        build: &BuildInfo::current(),
        device: config.device(),
    })
}
