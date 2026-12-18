//! Настройки датчиков сцены: частота, окно истории, ёмкости колец, список датчиков производителя.
//!
//! Приходят в составе `ShellConfig` (поле `scene_sensors`). Всё, что можно измерить и поменять без
//! пересборки, — число из конфига, а не из кода (правило проекта «конфиг — не хардкод»).
//! Нейтральная часть: собирается и проверяется на ПК, телефон только читает [`SceneSensorsSettings`].

use std::collections::BTreeSet;
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shell_contract::motion::SensorRate;
use shell_contract::raw_sensor::{RawSensorKind, RawSensorRequest};

/// Настройки датчиков сцены (сырые, как в файле настроек).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SceneSensorsConfig {
    /// Частота акселерометра и необработанных гироскопа и акселерометра, Гц. По умолчанию 400:
    /// предел bmi26x на OnePlus 11 (`dumpsys sensorservice`), как у гироскопа.
    pub raw_rate_hz: u32,
    /// Сколько миллисекунд истории держит кольцо непрерывного датчика. По умолчанию 10 000 `[estimate]`:
    /// писатель сцены забирает отсчёты по ходу, а запас нужен на случай, если накопитель на секунду-две
    /// задумается (иначе кольцо вытеснит отсчёты, и сцена получит явную потерю). 400 Гц × 10 с ≈ 4400
    /// отсчётов по 80 байт ≈ 350 КБ на датчик, кольца есть только пока датчик включён.
    pub raw_retained_ms: u64,
    /// Ёмкость кольца датчика «по изменению» (частоты у него нет, окно в секундах не определено). По
    /// умолчанию 512 `[estimate]`: датчики света у задней камеры меняются единицы раз в секунду.
    pub on_change_ring_capacity: usize,
    /// Строковые типы датчиков производителя (`ASensor_getStringType`), которые пишутся в сцену как есть.
    /// По умолчанию — датчики света у задней камеры OnePlus 11: цвет, мерцание, освещённость, спектр.
    pub vendor_string_types: Vec<String>,
}

impl Default for SceneSensorsConfig {
    fn default() -> Self {
        Self {
            raw_rate_hz: 400,
            raw_retained_ms: 10_000,
            on_change_ring_capacity: 512,
            vendor_string_types: vec![
                "qti.sensor.rgb_rear".to_owned(),
                "qti.sensor.flicker_rear".to_owned(),
                "qti.sensor.light_rear".to_owned(),
                "qti.sensor.spectral_rear".to_owned(),
            ],
        }
    }
}

/// Неверные настройки датчиков сцены.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SceneSensorsConfigError {
    #[error("scene_sensors.{field} должно быть больше нуля")]
    Zero { field: &'static str },
    #[error("scene_sensors.vendor_string_types: пустая строка вместо типа датчика")]
    EmptyVendorType,
    #[error("scene_sensors.vendor_string_types: тип {string_type:?} содержит нулевой символ")]
    VendorTypeWithNul { string_type: String },
    #[error("scene_sensors.vendor_string_types: тип {string_type:?} повторяется")]
    DuplicateVendorType { string_type: String },
}

/// Проверенные настройки датчиков сцены.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneSensorsSettings {
    pub raw_rate: SensorRate,
    pub raw_retained: Duration,
    pub on_change_ring_capacity: NonZeroUsize,
    pub vendor_string_types: Vec<String>,
}

impl SceneSensorsConfig {
    pub fn validate(&self) -> Result<SceneSensorsSettings, SceneSensorsConfigError> {
        let raw_rate = NonZeroU32::new(self.raw_rate_hz)
            .map(SensorRate::new)
            .ok_or(SceneSensorsConfigError::Zero { field: "raw_rate_hz" })?;
        if self.raw_retained_ms == 0 {
            return Err(SceneSensorsConfigError::Zero {
                field: "raw_retained_ms",
            });
        }
        let on_change_ring_capacity =
            NonZeroUsize::new(self.on_change_ring_capacity).ok_or(SceneSensorsConfigError::Zero {
                field: "on_change_ring_capacity",
            })?;
        let mut seen = BTreeSet::new();
        for string_type in &self.vendor_string_types {
            if string_type.is_empty() {
                return Err(SceneSensorsConfigError::EmptyVendorType);
            }
            if string_type.contains('\0') {
                return Err(SceneSensorsConfigError::VendorTypeWithNul {
                    string_type: string_type.clone(),
                });
            }
            if !seen.insert(string_type.as_str()) {
                return Err(SceneSensorsConfigError::DuplicateVendorType {
                    string_type: string_type.clone(),
                });
            }
        }
        Ok(SceneSensorsSettings {
            raw_rate,
            raw_retained: Duration::from_millis(self.raw_retained_ms),
            on_change_ring_capacity,
            vendor_string_types: self.vendor_string_types.clone(),
        })
    }
}

impl SceneSensorsSettings {
    /// Запросы на все датчики сцены: сначала три непрерывных на частоте настроек, затем датчики
    /// производителя «по изменению» в порядке списка. Порядок стабилен — от него зависит порядок записей сцены.
    pub fn requests(&self) -> Vec<RawSensorRequest> {
        let continuous = [
            RawSensorKind::Accelerometer,
            RawSensorKind::GyroscopeUncalibrated,
            RawSensorKind::AccelerometerUncalibrated,
        ]
        .into_iter()
        .map(|kind| RawSensorRequest::continuous(kind, self.raw_rate, self.raw_retained));
        let vendor = self.vendor_string_types.iter().map(|string_type| {
            RawSensorRequest::on_change(
                RawSensorKind::Vendor {
                    string_type: string_type.clone(),
                },
                self.on_change_ring_capacity,
            )
        });
        continuous.chain(vendor).collect()
    }
}

#[cfg(test)]
mod tests {
    use shell_contract::raw_sensor::RawSensorRate;

    use super::*;

    #[test]
    fn defaults_are_valid_and_request_every_scene_sensor_in_a_stable_order() {
        let settings = SceneSensorsConfig::default().validate().expect("умолчания допустимы");
        let requests = settings.requests();
        let kinds: Vec<String> = requests.iter().map(|request| request.kind.label()).collect();
        assert_eq!(
            kinds,
            vec![
                "accelerometer",
                "gyroscope_uncalibrated",
                "accelerometer_uncalibrated",
                "vendor:qti.sensor.rgb_rear",
                "vendor:qti.sensor.flicker_rear",
                "vendor:qti.sensor.light_rear",
                "vendor:qti.sensor.spectral_rear",
            ]
        );
        // Непрерывные — 400 Гц и кольцо на десять секунд с запасом; по изменению — без частоты.
        assert_eq!(requests[0].rate, RawSensorRate::Hertz(settings.raw_rate));
        assert_eq!(settings.raw_rate.hertz(), 400);
        assert_eq!(requests[0].ring_capacity.get(), 4400);
        assert_eq!(requests[3].rate, RawSensorRate::PlatformDefault);
        assert_eq!(requests[3].ring_capacity.get(), 512);
    }

    #[test]
    fn rate_window_capacity_and_vendor_list_come_from_the_config() {
        let config: SceneSensorsConfig = serde_json::from_str(
            r#"{"raw_rate_hz": 200, "raw_retained_ms": 2000, "on_change_ring_capacity": 16, "vendor_string_types": ["a.b"]}"#,
        )
        .expect("частичный конфиг");
        let requests = config.validate().expect("допустимо").requests();
        assert_eq!(requests.len(), 4);
        // 200 Гц × 2 с = 400, +10 %.
        assert_eq!(requests[0].ring_capacity.get(), 440);
        assert_eq!(requests[3].ring_capacity.get(), 16);
        assert_eq!(requests[3].kind.label(), "vendor:a.b");
        // Опечатка в имени поля — ошибка, а не молчаливое умолчание.
        assert!(serde_json::from_str::<SceneSensorsConfig>(r#"{"raw_rate": 200}"#).is_err());
    }

    #[test]
    fn empty_vendor_list_is_allowed_and_leaves_only_the_continuous_sensors() {
        let config = SceneSensorsConfig {
            vendor_string_types: Vec::new(),
            ..SceneSensorsConfig::default()
        };
        assert_eq!(config.validate().expect("допустимо").requests().len(), 3);
    }

    #[test]
    fn zero_values_name_the_offending_field() {
        for (config, field) in [
            (
                SceneSensorsConfig {
                    raw_rate_hz: 0,
                    ..SceneSensorsConfig::default()
                },
                "raw_rate_hz",
            ),
            (
                SceneSensorsConfig {
                    raw_retained_ms: 0,
                    ..SceneSensorsConfig::default()
                },
                "raw_retained_ms",
            ),
            (
                SceneSensorsConfig {
                    on_change_ring_capacity: 0,
                    ..SceneSensorsConfig::default()
                },
                "on_change_ring_capacity",
            ),
        ] {
            assert_eq!(config.validate(), Err(SceneSensorsConfigError::Zero { field }));
        }
    }

    #[test]
    fn bad_vendor_types_are_refused() {
        let with_types = |types: &[&str]| SceneSensorsConfig {
            vendor_string_types: types.iter().map(|string_type| (*string_type).to_owned()).collect(),
            ..SceneSensorsConfig::default()
        };
        assert_eq!(
            with_types(&["a", ""]).validate(),
            Err(SceneSensorsConfigError::EmptyVendorType)
        );
        assert_eq!(
            with_types(&["a", "b", "a"]).validate(),
            Err(SceneSensorsConfigError::DuplicateVendorType {
                string_type: "a".to_owned()
            })
        );
        assert!(matches!(
            with_types(&["a\0b"]).validate(),
            Err(SceneSensorsConfigError::VendorTypeWithNul { .. })
        ));
    }
}
