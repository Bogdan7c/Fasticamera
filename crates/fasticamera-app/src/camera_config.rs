//! Секция `camera` конфига нативной части: движок камеры, бэкенд Camera2 и параметры сценариев.
//!
//! Секция необязательна: Kotlin её пока не присылает, действуют значения по умолчанию владельцев
//! (`CameraEngineConfig`, `AndroidCameraConfig`, `CameraScenarioConfig`). Прислать можно частично,
//! опечатка в имени поля — ошибка (`deny_unknown_fields` на каждом уровне).

use camera_android::AndroidCameraConfig;
use camera_core::CameraEngineConfig;
use camera_core::config::CameraEngineConfigError;
use raw_frame_stream::{RawFrameStreamConfig, RawFrameStreamConfigError};
use serde::Deserialize;

use crate::auto_exposure_link::ExposureControllerKind;
use crate::camera_scenario_config::{CameraScenarioConfig, CameraScenarioConfigError};
use crate::video_recording::{PhotoStreamRate, VideoPoolPlan, VideoRecordingConfig, VideoRecordingConfigError};
use crate::video_stabilization_config::{VideoStabilizationConfig, VideoStabilizationConfigError};
use crate::viewfinder_autostart::{ViewfinderAutostartConfig, ViewfinderAutostartConfigError};
use crate::white_memory::{WhiteMemoryConfig, WhiteMemoryConfigError};

/// Запас таблицы происхождений запросов сверх длины серии с брекетингом. Разовые записи серии
/// (кадры брекета, триггер фокуса) не должны вытеснять друг друга, пока их результаты не пришли:
/// вытесненная запись превращает результат в `Unknown` и ломает сбор серии (находка ревью 08).
/// 8 — серия плюс несколько тапов фокуса, которые могут лететь одновременно.
pub const REQUEST_ORIGIN_MARGIN: usize = 8;

/// Настройки камеры целиком.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CameraConfig {
    /// Движок камеры: восстановление, роли, учёт темпа, очереди (`camera-core`).
    pub engine: CameraEngineConfig,
    /// Бэкенд на Camera2 NDK (`camera-android`).
    pub android: AndroidCameraConfig,
    /// Поток RAW-кадров между камерой и рендером: спаривание кадра с метаданными, размер пула
    /// буферов, кольцо снимков (`raw-frame-stream`, решения 40–43 сессии 05).
    pub raw_stream: RawFrameStreamConfig,
    /// Параметры smoke-сценариев камеры.
    pub scenarios: CameraScenarioConfig,
    /// Временная (до сессии 12) политика: открыть живой видоискатель при старте приложения.
    pub viewfinder_autostart: ViewfinderAutostartConfig,
    /// Чья автоэкспозиция ведёт камеру, заданная ПАРАМЕТРОМ ЗАПУСКА (`"own"` | `"vendor"`, сравнение A/B на
    /// телефоне, сессия 08a). `None` — параметра нет: решает настройка пользователя `advanced.metering`
    /// (сессия 16: «наша» → `own`, «телефона» → `vendor`), а без настроек — наша. Заданный параметр сильнее
    /// настройки (приёмка и замеры сравнивают оба исполнителя независимо от выбора владельца). Параметры нашего
    /// AE — `engine.three_a.exposure`. Читать через [`CameraConfig::exposure_controller_or_default`] или
    /// через решение запуска (`app_settings::startup`), а не поле напрямую.
    pub exposure_controller: Option<ExposureControllerKind>,
    /// Память белой: файл в папке приложения или её отсутствие (`{"mode": "file"|"none", ...}`). Приёмка на
    /// телефоне (`device-smoke.sh`) всегда выключает память, чтобы прогоны не трогали белую владельца.
    pub white_memory: WhiteMemoryConfig,
    /// Видеостабилизация: бюджеты задержки `look-ahead` по режимам, заданные ПАРАМЕТРАМИ ЗАПУСКА
    /// (`stab_budget_standard_ms`, `stab_budget_action_ms`; сравнение A/B на телефоне без пересборки). Без
    /// параметров — умолчания стабилизатора (`≈ 67` и `≈ 133 мс`).
    pub video_stabilization: VideoStabilizationConfig,
    /// Надзор за идущей записью видео: сколько ждать кадров камеры, прежде чем остановить запись и сохранить файл.
    pub video_recording: VideoRecordingConfig,
}

/// Какая часть секции `camera` неверна.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CameraConfigError {
    #[error("camera.engine: {0}")]
    Engine(#[from] CameraEngineConfigError),
    #[error("camera.android: {0}")]
    Android(#[from] camera_android::ConfigError),
    #[error("{0}")]
    RawStream(#[from] RawFrameStreamConfigError),
    #[error("camera.scenarios: {0}")]
    Scenarios(#[from] CameraScenarioConfigError),
    #[error("{0}")]
    ViewfinderAutostart(#[from] ViewfinderAutostartConfigError),
    #[error("{0}")]
    WhiteMemory(#[from] WhiteMemoryConfigError),
    #[error("{0}")]
    VideoStabilization(#[from] VideoStabilizationConfigError),
    #[error("{0}")]
    VideoRecording(#[from] VideoRecordingConfigError),
    #[error(
        "camera.android.request_origin_capacity ({capacity}) должно быть не меньше \
         camera.engine.three_a.max_bracket_frames ({bracket_limit}) + {margin}: записи серии вытеснят друг друга"
    )]
    RequestOriginTooSmallForBracket {
        capacity: usize,
        bracket_limit: usize,
        margin: usize,
    },
}

impl CameraConfig {
    /// Проверяет все части; первая найденная ошибка — в результате.
    pub fn validate(&self) -> Result<(), CameraConfigError> {
        self.engine.validate()?;
        self.android.validate()?;
        self.raw_stream.validate()?;
        self.scenarios.validate()?;
        self.viewfinder_autostart.validate()?;
        self.white_memory.validate()?;
        self.video_stabilization.validate()?;
        self.video_recording.validate()?;
        self.validate_request_origin_capacity()
    }

    /// План пула кадров видео: бюджеты стабилизатора и база потока `PHOTO` по частоте автозапуска видоискателя.
    ///
    /// Один источник для создания основного потока кадров (`provision_photo_stream_baseline`) и для взвода превью:
    /// база, с которой начат поток, и база, которую считает взвод, не могут разойтись.
    pub fn video_pool_plan(&self) -> Result<VideoPoolPlan, CameraConfigError> {
        let budgets = self.video_stabilization.latency_budgets()?;
        let autostart_mode = self.viewfinder_autostart.resolve()?.mode;
        Ok(VideoPoolPlan::new(
            budgets,
            PhotoStreamRate::of_stream(autostart_mode.frame_rate),
        ))
    }

    /// Исполнитель экспозиции, когда настройки пользователя не вмешиваются (тесты, стенды, запуск без хранилища):
    /// параметр запуска, а без него — наш.
    pub fn exposure_controller_or_default(&self) -> ExposureControllerKind {
        self.exposure_controller.unwrap_or_default()
    }

    /// Защита от мерцания, с которой стартует движок при ЛЮБОМ исполнителе экспозиции: политика нашего AE из
    /// `engine.three_a.exposure.flicker` и частота сети из `android.mains_frequency`. Запуск приложения кладёт
    /// туда выбор пользователя (`app_settings::startup`), поэтому вендорский и наш AE стартуют одинаково.
    pub fn startup_flicker_protection(&self) -> camera_contract::three_a::FlickerProtectionSetting {
        self.engine
            .three_a
            .exposure
            .flicker
            .setting_for(self.android.mains_frequency)
    }

    /// Согласованность двух владельцев: таблица происхождений бэкенда вмещает целую серию движка.
    fn validate_request_origin_capacity(&self) -> Result<(), CameraConfigError> {
        let bracket_limit = self.engine.three_a.max_bracket_frames;
        let capacity = self.android.request_origin_capacity;
        if capacity < bracket_limit + REQUEST_ORIGIN_MARGIN {
            return Err(CameraConfigError::RequestOriginTooSmallForBracket {
                capacity,
                bracket_limit,
                margin: REQUEST_ORIGIN_MARGIN,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "camera_config_tests.rs"]
mod tests;
