//! Профиль движения: разбор файла, исходы и перевод в пиксели буфера.

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::lens_shading::ValidAreaOnSensor;

use super::*;

/// Файл профиля этого телефона из репозитория — тот, что читают замер и стенд.
const DEVICE_PROFILE: &str = include_str!("../../../device-profiles/oneplus-cph2447/camera-motion.json");

fn rect(left: u32, top: u32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        left,
        top,
        size: PixelSize { width, height },
    }
}

fn full_sensor_stream(width: u32, height: u32) -> StreamGeometryFacts {
    StreamGeometryFacts {
        sensor_orientation: SensorOrientation::Degrees90,
        valid_area: rect(0, 0, width, height),
        sensor_area: ValidAreaOnSensor {
            active_array: PixelSize { width, height },
            rect: rect(0, 0, width, height),
        },
    }
}

#[test]
fn device_profile_from_repository_parses_and_gives_main_camera_geometry() {
    let profile = DeviceMotionProfile::parse(DEVICE_PROFILE).expect("профиль телефона");
    let geometry = profile
        .geometry_for("2", &full_sensor_stream(4096, 3072))
        .expect("основная");
    // Поток во весь сенсор: числа профиля переходят в буфер без изменений.
    assert!((geometry.focal_px() - 2865.85).abs() < 1e-9);
    assert_eq!(geometry.principal_point(), BufferPoint::new(2040.3, 1515.4));
    assert_eq!(geometry.stabilization(), OpticalStabilization::ActiveUnreported);
    // Ширик и фронт — без стабилизации.
    let wide = profile
        .geometry_for("3", &full_sensor_stream(4000, 3000))
        .expect("ширик");
    assert_eq!(wide.stabilization(), OpticalStabilization::Absent);
}

#[test]
fn central_16_by_9_band_shifts_the_axis_up_by_the_band_offset() {
    let profile = DeviceMotionProfile::parse(DEVICE_PROFILE).expect("профиль");
    // Основная 16:9@60: буфер 4096×2304 — строки 384..2687 сенсора (00).
    let band = StreamGeometryFacts {
        sensor_orientation: SensorOrientation::Degrees90,
        valid_area: rect(0, 0, 4096, 2304),
        sensor_area: ValidAreaOnSensor {
            active_array: PixelSize {
                width: 4096,
                height: 3072,
            },
            rect: rect(0, 384, 4096, 2304),
        },
    };
    let geometry = profile.geometry_for("2", &band).expect("основная 16:9");
    assert!(
        (geometry.principal_point().y - (1515.4 - 384.0)).abs() < 1e-9,
        "{:?}",
        geometry.principal_point()
    );
    assert!(
        (geometry.focal_px() - 2865.85).abs() < 1e-9,
        "без биннинга фокус прежний"
    );
}

#[test]
fn binned_stream_scales_focal_and_axis() {
    let profile = DeviceMotionProfile::parse(DEVICE_PROFILE).expect("профиль");
    // Буфер вдвое меньше активной области: пиксель буфера = 2×2 пикселя сенсора.
    let binned = StreamGeometryFacts {
        sensor_orientation: SensorOrientation::Degrees90,
        valid_area: rect(0, 0, 2048, 1536),
        sensor_area: ValidAreaOnSensor {
            active_array: PixelSize {
                width: 4096,
                height: 3072,
            },
            rect: rect(0, 0, 4096, 3072),
        },
    };
    let geometry = profile.geometry_for("2", &binned).expect("биннинг");
    assert!((geometry.focal_px() - 2865.85 / 2.0).abs() < 1e-9);
    assert_eq!(geometry.principal_point(), BufferPoint::new(2040.3 / 2.0, 1515.4 / 2.0));
}

#[test]
fn camera_absent_from_profile_is_a_named_outcome() {
    let profile = DeviceMotionProfile::parse(DEVICE_PROFILE).expect("профиль");
    let missing = profile.geometry_for("4", &full_sensor_stream(4096, 3072));
    assert_eq!(
        missing,
        Err(MotionProfileLookupError::CameraNotInProfile { camera: "4".into() })
    );
}

#[test]
fn clock_offset_is_read_per_camera() {
    // В файле телефона — замер denoise 04: +3 мс у всех камер (один гироскоп).
    // Поправка приходит вместе с геометрией — отдельного пути, который можно забыть, нет.
    let clock_of = |profile: &DeviceMotionProfile, camera: &str| {
        profile
            .geometry_for(camera, &full_sensor_stream(4000, 3000))
            .expect("камера есть в профиле")
            .clock_offset()
    };
    let profile = DeviceMotionProfile::parse(DEVICE_PROFILE).expect("профиль");
    assert_eq!(clock_of(&profile, "3"), ClockOffset::from_nanos(3_000_000));
    // Своё значение у одной камеры не задевает соседей.
    let text = DEVICE_PROFILE.replacen("\"clock_offset_ns\": 3000000", "\"clock_offset_ns\": 2500000", 1);
    let edited = DeviceMotionProfile::parse(&text).expect("профиль");
    assert_eq!(clock_of(&edited, "2"), ClockOffset::from_nanos(2_500_000));
    assert_eq!(clock_of(&edited, "3"), ClockOffset::from_nanos(3_000_000));
}

#[test]
fn wrong_schema_duplicate_camera_and_unknown_key_are_distinct_errors() {
    let wrong_schema = DEVICE_PROFILE.replace(MOTION_PROFILE_SCHEMA, "fasticamera.camera-motion/9");
    assert!(matches!(
        DeviceMotionProfile::parse(&wrong_schema),
        Err(MotionProfileError::WrongSchema { .. })
    ));

    let duplicate = DEVICE_PROFILE.replace("\"camera\": \"3\"", "\"camera\": \"2\"");
    assert!(matches!(
        DeviceMotionProfile::parse(&duplicate),
        Err(MotionProfileError::DuplicateCamera { camera }) if camera == "2"
    ));

    let unknown_key = DEVICE_PROFILE.replacen("\"facing\": \"back\",", "\"facing\": \"back\", \"ois_gain\": 1.0,", 1);
    assert!(matches!(
        DeviceMotionProfile::parse(&unknown_key),
        Err(MotionProfileError::Malformed(_))
    ));
}

#[test]
fn non_positive_focal_in_profile_is_rejected_on_lookup() {
    let text = DEVICE_PROFILE.replace("\"focal_px\": 2865.85", "\"focal_px\": 0.0");
    let profile = DeviceMotionProfile::parse(&text).expect("файл разбирается, геометрия — нет");
    assert!(matches!(
        profile.geometry_for("2", &full_sensor_stream(4096, 3072)),
        Err(MotionProfileLookupError::Geometry(
            GeometryError::NonPositiveFocal { .. }
        ))
    ));
}
