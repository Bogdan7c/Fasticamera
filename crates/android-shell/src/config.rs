//! Настройки оболочки: ёмкости, таймауты, частоты датчиков.
//!
//! Приходят в составе конфига нативной части (`RuntimeConfig`, поле `shell`) из Kotlin.
//! Каждое поле необязательно: отсутствующее берётся из значения по умолчанию ниже
//! (с объяснением, откуда число). Опечатка в имени поля — ошибка, а не молчаливый дефолт.

use std::num::NonZeroU32;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shell_contract::event_queue::ShellQueueConfig;
use shell_contract::motion::{GyroRequest, SensorRate};

use crate::encoder_experiment::{EncoderExperiment, EncoderExperimentError, EncoderMaxBFrames, EncoderMuxerWrite};
use crate::encoder_operating_rate::{EncoderOperatingRate, EncoderOperatingRateError};
use crate::gravity_source::{GravityConfig, GravityConfigError, GravitySettings};
use crate::orientation_classifier::{OrientationClassifierConfig, OrientationConfigError};
use crate::sample_thinner::{MinIntervalPercent, MinIntervalPercentError};
use crate::scene_sensors_config::{SceneSensorsConfig, SceneSensorsConfigError, SceneSensorsSettings};

/// Минимальный период опроса запаса тепла: Android отвечает NaN, если спрашивать чаще раза
/// в секунду (документация `AThermal_getThermalHeadroom`).
const MIN_THERMAL_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShellConfig {
    /// Ёмкости очереди событий (касания / остальные).
    pub queue: ShellQueueConfig,
    /// Сколько `surfaceDestroyed` ждёт подтверждения от владельца рендера, мс. По умолчанию
    /// 500: отпустить swapchain — единицы миллисекунд, а дольше держать главный поток
    /// Android опасно (ANR через 5 с).
    pub surface_release_timeout_ms: u64,
    /// Ёмкость очереди команд к платформе (вибрация, разрешение…). По умолчанию 32:
    /// колесо зума даёт до ~30 тиков в секунду.
    pub command_queue_capacity: usize,
    /// Период опроса запаса тепла, мс (не меньше 1000). По умолчанию 2000.
    pub thermal_poll_interval_ms: u64,
    /// Частота гироскопа по умолчанию, Гц. 400 — требование V3 README.
    pub gyro_rate_hz: u32,
    /// Сколько миллисекунд истории гироскопа держит кольцо. 5 с ≈ 2200 показаний по 24 байта ≈ 55 КБ.
    pub gyro_retained_ms: u64,
    /// Частота акселерометра для ориентации, Гц. 50 — достаточно для поворота иконок.
    pub accelerometer_rate_hz: u32,
    /// Какую долю периода выдерживает вход классификатора ориентации, проценты (`1..=100`): отсчёт акселерометра
    /// может прийти раньше срока не больше чем на `100 − процент` периода. По умолчанию 75 `[estimate]`: если
    /// платформа гонит акселерометр быстрее 50 Гц ради датчиков сцены, ориентация всё равно получает ровно 50 Гц,
    /// а обычное дрожание частоты (отсчёт на 3–4 мс раньше срока, допуск 5 мс) не выбрасывает отсчёты.
    pub orientation_min_interval_percent: u32,
    /// Пороги классификатора ориентации.
    pub orientation: OrientationClassifierConfig,
    /// Гравитация для блика стекла: частота, фильтр отката на акселерометр, длина истории для сцены.
    pub gravity: GravityConfig,
    /// Датчики сцены RAW: частота и история необработанных датчиков, список датчиков производителя.
    pub scene_sensors: SceneSensorsConfig,
    /// Рабочая частота видеокодера в процентах от частоты файла (`KEY_OPERATING_RATE = fps × N / 100`), `100..=400`.
    /// По умолчанию 100 (рабочая = частоте файла, как было всегда). Параметр запуска `encoder_operating_rate_percent`
    /// нужен владельцу для сравнения A/B на телефоне без пересборки; вне диапазона запуск отвергается.
    pub encoder_operating_rate_percent: u32,
    /// Максимум B-кадров кодера (`KEY_MAX_B_FRAMES`), `0..=4`. Поля нет — ключ в формат не кладётся (решает драйвер);
    /// `0` — явный запрет B-кадров. Параметр запуска `encoder_max_b_frames` для замера на телефоне.
    pub encoder_max_b_frames: Option<u32>,
    /// Как писать сжатые видеопакеты в `MediaMuxer`: `inline` (умолчание, поток слива пишет сам) или `decoupled`
    /// (отдельный поток через ограниченную очередь). Параметр запуска `encoder_muxer_write`.
    pub encoder_muxer_write: EncoderMuxerWrite,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            queue: ShellQueueConfig::default(),
            surface_release_timeout_ms: 500,
            command_queue_capacity: 32,
            thermal_poll_interval_ms: 2000,
            gyro_rate_hz: 400,
            gyro_retained_ms: 5000,
            accelerometer_rate_hz: 50,
            orientation_min_interval_percent: 75,
            orientation: OrientationClassifierConfig::default(),
            gravity: GravityConfig::default(),
            scene_sensors: SceneSensorsConfig::default(),
            encoder_operating_rate_percent: 100,
            encoder_max_b_frames: None,
            encoder_muxer_write: EncoderMuxerWrite::Inline,
        }
    }
}

/// Неверные настройки оболочки.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ShellConfigError {
    #[error("{field} должно быть больше нуля")]
    Zero { field: &'static str },
    #[error("thermal_poll_interval_ms = {0}: Android разрешает опрос не чаще раза в секунду (≥ 1000)")]
    ThermalPollTooFrequent(u64),
    #[error("ориентация: {0}")]
    Orientation(#[from] OrientationConfigError),
    #[error("гравитация: {0}")]
    Gravity(#[from] GravityConfigError),
    #[error("orientation_min_interval_percent: {0}")]
    OrientationInputThinning(#[from] MinIntervalPercentError),
    #[error("датчики сцены: {0}")]
    SceneSensors(#[from] SceneSensorsConfigError),
    #[error("{0}")]
    EncoderOperatingRate(#[from] EncoderOperatingRateError),
    #[error("{0}")]
    EncoderExperiment(#[from] EncoderExperimentError),
}

/// Проверенные настройки в виде, удобном коду оболочки.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedShellConfig {
    pub queue: ShellQueueConfig,
    pub surface_release_timeout: Duration,
    pub command_queue_capacity: usize,
    pub thermal_poll_interval: Duration,
    pub default_gyro_request: GyroRequest,
    pub accelerometer_rate: SensorRate,
    /// Доля периода между отсчётами, доходящими до классификатора ориентации.
    pub orientation_min_interval: MinIntervalPercent,
    pub orientation: OrientationClassifierConfig,
    pub gravity: GravitySettings,
    /// Датчики сцены RAW.
    pub scene_sensors: SceneSensorsSettings,
    /// Рабочая частота видеокодера относительно частоты файла (кодер на любом пути записи: продукт, `.mov`, проба).
    pub encoder_operating_rate: EncoderOperatingRate,
    /// Переключатели кодера для замеров (B-кадры, способ записи пакетов в муксер); умолчание — поведение без параметров.
    pub encoder_experiment: EncoderExperiment,
}

impl ShellConfig {
    pub fn validate(&self) -> Result<ValidatedShellConfig, ShellConfigError> {
        let nonzero_rate = |hertz: u32, field| NonZeroU32::new(hertz).ok_or(ShellConfigError::Zero { field });
        if self.surface_release_timeout_ms == 0 {
            return Err(ShellConfigError::Zero {
                field: "surface_release_timeout_ms",
            });
        }
        if self.command_queue_capacity == 0 {
            return Err(ShellConfigError::Zero {
                field: "command_queue_capacity",
            });
        }
        let thermal_poll_interval = Duration::from_millis(self.thermal_poll_interval_ms);
        if thermal_poll_interval < MIN_THERMAL_POLL_INTERVAL {
            return Err(ShellConfigError::ThermalPollTooFrequent(self.thermal_poll_interval_ms));
        }
        if self.queue.touch_capacity == 0 || self.queue.critical_capacity == 0 {
            return Err(ShellConfigError::Zero {
                field: "queue.touch_capacity / queue.critical_capacity",
            });
        }
        Ok(ValidatedShellConfig {
            queue: self.queue,
            surface_release_timeout: Duration::from_millis(self.surface_release_timeout_ms),
            command_queue_capacity: self.command_queue_capacity,
            thermal_poll_interval,
            default_gyro_request: GyroRequest {
                rate: SensorRate::new(nonzero_rate(self.gyro_rate_hz, "gyro_rate_hz")?),
                retained: Duration::from_millis(self.gyro_retained_ms),
            },
            accelerometer_rate: SensorRate::new(nonzero_rate(self.accelerometer_rate_hz, "accelerometer_rate_hz")?),
            orientation_min_interval: MinIntervalPercent::new(self.orientation_min_interval_percent)?,
            orientation: self.orientation.validate()?,
            gravity: self.gravity.validate()?,
            scene_sensors: self.scene_sensors.validate()?,
            encoder_operating_rate: EncoderOperatingRate::from_percent(self.encoder_operating_rate_percent)?,
            encoder_experiment: EncoderExperiment {
                max_b_frames: EncoderMaxBFrames::from_config(self.encoder_max_b_frames)?,
                muxer_write: self.encoder_muxer_write,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_match_plan() {
        let validated = ShellConfig::default().validate().expect("дефолты валидны");
        assert_eq!(validated.default_gyro_request.rate.hertz(), 400);
        assert_eq!(validated.surface_release_timeout, Duration::from_millis(500));
        assert_eq!(validated.thermal_poll_interval, Duration::from_secs(2));
    }

    #[test]
    fn partial_json_fills_defaults_and_typo_is_error() {
        let partial: ShellConfig =
            serde_json::from_str(r#"{"gyro_rate_hz": 200, "queue": {"touch_capacity": 8}}"#).expect("частичный конфиг");
        assert_eq!(partial.gyro_rate_hz, 200);
        assert_eq!(partial.queue.touch_capacity, 8);
        assert_eq!(
            partial.queue.critical_capacity,
            ShellQueueConfig::default().critical_capacity
        );
        assert_eq!(partial.accelerometer_rate_hz, 50);
        assert!(serde_json::from_str::<ShellConfig>(r#"{"gyro_rate": 200}"#).is_err());
    }

    #[test]
    fn too_frequent_thermal_poll_is_rejected() {
        let config = ShellConfig {
            thermal_poll_interval_ms: 500,
            ..ShellConfig::default()
        };
        assert_eq!(config.validate(), Err(ShellConfigError::ThermalPollTooFrequent(500)));
    }

    #[test]
    fn the_encoder_operating_rate_defaults_to_the_file_rate_and_reads_the_launch_percent() {
        let defaults = ShellConfig::default().validate().expect("дефолты валидны");
        assert_eq!(defaults.encoder_operating_rate, EncoderOperatingRate::MatchesFrameRate);

        let raised: ShellConfig =
            serde_json::from_str(r#"{"encoder_operating_rate_percent": 150}"#).expect("процент запуска читается");
        let validated = raised.validate().expect("150% допустимо");
        assert_eq!(validated.encoder_operating_rate.percent(), 150);
        assert_eq!(validated.encoder_operating_rate.operating_rate_for(60), 90);
    }

    #[test]
    fn an_operating_rate_outside_100_to_400_refuses_the_whole_config_naming_the_field() {
        for outside in [0, 99, 401] {
            let config = ShellConfig {
                encoder_operating_rate_percent: outside,
                ..ShellConfig::default()
            };
            let error = config.validate().expect_err("вне диапазона");
            assert_eq!(
                error,
                ShellConfigError::EncoderOperatingRate(EncoderOperatingRateError { value: outside })
            );
            assert!(error.to_string().contains("encoder_operating_rate_percent"), "{error}");
        }
        // Нечисловая строка от запуска не превращается молча в умолчание: разбор JSON её отвергает.
        assert!(serde_json::from_str::<ShellConfig>(r#"{"encoder_operating_rate_percent": "abc"}"#).is_err());
        assert!(serde_json::from_str::<ShellConfig>(r#"{"encoder_operating_rate_percent": 150.5}"#).is_err());
    }

    #[test]
    fn the_encoder_experiment_defaults_to_the_old_behaviour_and_reads_the_launch_values() {
        let defaults = ShellConfig::default().validate().expect("дефолты валидны");
        assert_eq!(defaults.encoder_experiment, EncoderExperiment::default());
        assert_eq!(defaults.encoder_experiment.max_b_frames, EncoderMaxBFrames::NotSet);
        assert_eq!(defaults.encoder_experiment.muxer_write, EncoderMuxerWrite::Inline);

        let requested: ShellConfig =
            serde_json::from_str(r#"{"encoder_max_b_frames": 0, "encoder_muxer_write": "decoupled"}"#)
                .expect("значения запуска читаются");
        let validated = requested.validate().expect("допустимо");
        assert_eq!(validated.encoder_experiment.max_b_frames.requested_limit(), Some(0));
        assert_eq!(validated.encoder_experiment.muxer_write, EncoderMuxerWrite::Decoupled);
        // Соседние настройки не задеты.
        assert_eq!(validated.encoder_operating_rate, EncoderOperatingRate::MatchesFrameRate);
    }

    #[test]
    fn a_bad_encoder_experiment_refuses_the_whole_config_naming_the_field() {
        let too_many = ShellConfig {
            encoder_max_b_frames: Some(5),
            ..ShellConfig::default()
        };
        let error = too_many.validate().expect_err("5 B-кадров вне предела");
        assert!(error.to_string().contains("encoder_max_b_frames"), "{error}");
        // Неизвестный режим и нечисловое значение не превращаются молча в умолчание: разбор JSON их отвергает.
        assert!(serde_json::from_str::<ShellConfig>(r#"{"encoder_muxer_write": "threaded"}"#).is_err());
        assert!(serde_json::from_str::<ShellConfig>(r#"{"encoder_max_b_frames": "abc"}"#).is_err());
        assert!(serde_json::from_str::<ShellConfig>(r#"{"encoder_max_b_frames": -1}"#).is_err());
    }

    #[test]
    fn zero_values_are_rejected_with_field_name() {
        let config = ShellConfig {
            gyro_rate_hz: 0,
            ..ShellConfig::default()
        };
        assert_eq!(config.validate(), Err(ShellConfigError::Zero { field: "gyro_rate_hz" }));
        let config = ShellConfig {
            command_queue_capacity: 0,
            ..ShellConfig::default()
        };
        assert!(matches!(config.validate(), Err(ShellConfigError::Zero { .. })));
    }

    #[test]
    fn the_scene_accelerometer_rate_does_not_touch_the_orientation_rate() {
        let defaults = ShellConfig::default().validate().expect("дефолты валидны");
        // Ориентация — по-прежнему 50 Гц, сцена — 400 Гц на своей регистрации.
        assert_eq!(defaults.accelerometer_rate.hertz(), 50);
        assert_eq!(defaults.scene_sensors.raw_rate.hertz(), 400);
        assert_eq!(defaults.orientation_min_interval.percent(), 75);

        let scene_only: ShellConfig =
            serde_json::from_str(r#"{"scene_sensors": {"raw_rate_hz": 100}}"#).expect("частичный конфиг");
        let validated = scene_only.validate().expect("допустимо");
        assert_eq!(validated.scene_sensors.raw_rate.hertz(), 100);
        assert_eq!(validated.accelerometer_rate.hertz(), 50);
        assert_eq!(validated.default_gyro_request.rate.hertz(), 400);
    }

    #[test]
    fn bad_scene_sensor_and_thinning_settings_refuse_the_whole_config_naming_the_field() {
        let zero_rate = ShellConfig {
            scene_sensors: SceneSensorsConfig {
                raw_rate_hz: 0,
                ..SceneSensorsConfig::default()
            },
            ..ShellConfig::default()
        };
        let error = zero_rate.validate().expect_err("нулевая частота");
        assert!(error.to_string().contains("raw_rate_hz"), "{error}");
        let bad_percent = ShellConfig {
            orientation_min_interval_percent: 0,
            ..ShellConfig::default()
        };
        let error = bad_percent.validate().expect_err("0 %");
        assert!(
            error.to_string().contains("orientation_min_interval_percent"),
            "{error}"
        );
        let no_gravity_history = ShellConfig {
            gravity: GravityConfig {
                history_ms: 0,
                ..GravityConfig::default()
            },
            ..ShellConfig::default()
        };
        assert!(no_gravity_history.validate().is_err());
    }
}
