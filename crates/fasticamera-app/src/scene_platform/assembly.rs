//! Сборка платформы RAW-сцены (sim-04, P7b): превращает готовые куски приложения в [`SceneRecordingWiring`].
//!
//! Две фазы, потому что потоки кадров живут раньше камеры:
//! 1. [`create_stream_control`] — ДО старта камеры: потоки получают тумблер (флаг чтения процессором и очередь
//!    рекордера), иначе первый же поток камеры собрался бы без чтения, и сцене пришлось бы его перезапускать;
//! 2. [`assemble_wiring`] — после старта камеры: подключается перезапуск потока (ручка движка), собираются порты.
//!
//! Нет каталога сцен в конфиге запуска — ни той, ни другой фазы: служба сцены не создаётся, потоки и камера работают
//! как до сцен (нулевая цена, E63).

use std::sync::Arc;

use camera_contract::raw_metadata::CameraDescriptionSource;
use raw_frame_stream::RawFrameStream;
use raw_series_recorder::{FileFramesStorage, ScenePorts};
use settings_contract::RawSceneSwitch;
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::motion::{GyroRequest, MotionSource};
use shell_contract::raw_sensor::SceneSensorSource as PlatformSceneSensors;
use shell_contract::thermal::ThermalSource;
use shell_contract::time_source::SharedTimeSource;

use super::{
    ConfigTextSource, HandleStreamRestarter, RawSceneStreamPort, SceneAudio, SceneAudioSettings, SceneConfigTexts,
    SceneSensors, SceneStreamControl, SceneStreamSettings, StatvfsFreeSpace, SystemSceneClock,
};
use crate::scene_recording::{
    FullResultCopyPort, RawSceneSection, SceneCatalog, SceneClosingLog, SceneDenoiseMemorySource, ScenePlatform,
    SceneRecordingWiring, SceneStreamSource,
};

/// Управление потоками кадров, если сцены включены в конфиге запуска (есть каталог), и желание из тумблера уже
/// поставлено. `initial_switch` — ДЕЙСТВУЮЩЕЕ значение тумблера на старте (закреп запуска поверх выбора человека).
pub fn create_stream_control(
    section: &RawSceneSection,
    main_stream: RawFrameStream,
    secondary_stream: RawFrameStream,
    initial_switch: RawSceneSwitch,
) -> Option<Arc<SceneStreamControl>> {
    section.directory.as_ref()?;
    let control = Arc::new(SceneStreamControl::new(
        main_stream,
        secondary_stream,
        SceneStreamSettings {
            queue_plan: section.recorder.queue_plan(),
            fence_timeout: std::time::Duration::from_millis(u64::from(section.recorder.fence_timeout_ms)),
            rebuild_timeout: section.stream_rebuild_timeout(),
            rebuild_poll: section.stream_rebuild_poll(),
        },
    ));
    control.set_wanted(initial_switch);
    Some(control)
}

/// Что нужно сборке от платформы, кроме потоков кадров.
pub struct ScenePlatformParts {
    /// Источник движения (гравитация) и гироскоп сцены с общей подпиской ([`super::SharedGyroSource`] — один объект).
    pub motion: Arc<dyn MotionSource>,
    pub scene_gyro: Arc<dyn super::SceneGyroSource>,
    pub gyro_request: GyroRequest,
    /// Датчики сцены оболочки (необработанные, свет у задней камеры).
    pub platform_sensors: Arc<dyn PlatformSceneSensors>,
    /// Захват звука; `None` — сцена без звука.
    pub audio_capture: Option<Arc<dyn AudioCaptureService>>,
    pub thermal: Arc<dyn ThermalSource>,
    pub camera_descriptions: Arc<dyn CameraDescriptionSource>,
    pub full_result_copy: Arc<dyn FullResultCopyPort>,
    /// Источники снимков конфигурации.
    pub config_sources: Vec<ConfigTextSource>,
    /// Память шумодава: от неё зависит длина разгона сцены.
    pub denoise_memory: Arc<dyn SceneDenoiseMemorySource>,
    /// Часы приложения: метка `BOOTTIME` манифеста и пауз, таймер записи на экране.
    pub time: SharedTimeSource,
}

/// Собирает службу сцены поверх управления потоками. `None` — каталога нет (сюда не дойти, если управление создано
/// по [`create_stream_control`]; проверка остаётся, чтобы подпись не обещала лишнего).
pub fn assemble_wiring(
    section: &RawSceneSection,
    control: &Arc<SceneStreamControl>,
    parts: ScenePlatformParts,
) -> Option<SceneRecordingWiring> {
    let directory = section.directory.clone()?;
    let ScenePlatformParts {
        motion,
        scene_gyro,
        gyro_request,
        platform_sensors,
        audio_capture,
        thermal,
        camera_descriptions,
        full_result_copy,
        config_sources,
        denoise_memory,
        time,
    } = parts;
    let platform = ScenePlatform {
        streams: Arc::clone(control) as Arc<dyn SceneStreamSource>,
        recorder_ports: ScenePorts {
            free_space: Arc::new(StatvfsFreeSpace),
            time,
            date: Arc::new(SystemSceneClock),
            frames_storage: Arc::new(FileFramesStorage),
            // Потери камеры считает основной поток: он есть у каждой сцены.
            stream_loss: Arc::new(control.main_stream_handle()),
            thermal,
            camera_descriptions,
        },
        sensors: Arc::new(SceneSensors::new(scene_gyro, motion, gyro_request, platform_sensors)),
        audio: Arc::new(SceneAudio::new(
            audio_capture,
            SceneAudioSettings {
                sample_rate_hz: section.audio_sample_rate_hz,
                channel_count: section.audio_channel_count,
                prefer_24bit: section.audio_prefer_24bit,
            },
        )),
        full_result_copy,
        config: Arc::new(SceneConfigTexts::new(config_sources)),
        denoise_memory,
    };
    Some(SceneRecordingWiring {
        config: section.clone(),
        platform,
        catalog: SceneCatalog::new(directory),
        stream_port: Some(Arc::clone(control) as Arc<dyn RawSceneStreamPort>),
        // Обмен с рендером даёт общая сборка (`SceneRecordingWiring::with_reference_capture`).
        reference_capture: None,
        closings: SceneClosingLog::default(),
    })
}

/// Подключает перезапуск потока к ручке движка камеры. Камеры нет — перезапускать нечем: расхождение потока с
/// тумблером останется, а сцена откажет понятным «поток собран без чтения».
pub fn attach_camera_restart(control: &SceneStreamControl, camera: Option<camera_core::CameraHandle>) {
    match camera {
        Some(handle) => control.attach_restarter(Arc::new(HandleStreamRestarter::new(handle))),
        None => tracing::warn!(
            target: "fasticamera::scene_platform",
            "движка камеры нет: поток кадров под тумблер RAW Scene перезапускать нечем"
        ),
    }
}
