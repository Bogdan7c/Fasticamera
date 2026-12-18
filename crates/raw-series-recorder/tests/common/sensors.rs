//! Описания и показания датчиков для тестов рекордера: один набор на все тестовые файлы.

use raw_series::scene::{SensorDescriptor, SensorKind, SensorReporting};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};
use shell_contract::raw_sensor::{
    PlatformValue, RawSensorDescription, RawSensorKind, RawSensorRate, SensorPlatformInfo, SensorReportingMode,
};

pub fn descriptor(kind: SensorKind, name: &str, values: u8) -> SensorDescriptor {
    SensorDescriptor {
        kind,
        name: name.to_owned(),
        vendor: "test".to_owned(),
        platform_type: 1,
        platform_string_type: format!("test.{name}"),
        version: Some(1),
        resolution: Some(0.001),
        max_range: Some(100.0),
        min_delay_us: Some(2_500),
        requested_rate_hz: Some(400.0),
        value_count: values,
        reporting_mode: Some(SensorReporting::Continuous),
        is_wake_up: Some(false),
        fifo_max_events: Some(3_000),
        fifo_reserved_events: Some(0),
    }
}

pub fn raw_description(kind: RawSensorKind, name: &str) -> RawSensorDescription {
    RawSensorDescription {
        kind,
        requested_rate: RawSensorRate::PlatformDefault,
        platform: SensorPlatformInfo {
            name: name.to_owned(),
            vendor: "test".to_owned(),
            type_code: 65_000,
            string_type: format!("test.{name}"),
            handle: Some(3),
            is_wake_up: false,
            version: PlatformValue::NotExposedByNdk,
            resolution: 1.0,
            max_range: PlatformValue::NotExposedByNdk,
            min_delay_us: 0,
            max_delay_us: PlatformValue::NotExposedByNdk,
            reporting_mode: SensorReportingMode::OnChange,
            // Платформа сообщает -1, когда размер очереди недопустим: в сцене это число хранится как есть.
            fifo_max_events: -1,
            fifo_reserved_events: 0,
        },
    }
}

pub fn gyro_at(nanos: i64) -> GyroSample {
    GyroSample {
        time: BoottimeNanos::from_nanos(nanos),
        velocity: AngularVelocity {
            x_rad_per_s: (nanos % 1000) as f32,
            y_rad_per_s: 1.0,
            z_rad_per_s: 2.0,
        },
    }
}
