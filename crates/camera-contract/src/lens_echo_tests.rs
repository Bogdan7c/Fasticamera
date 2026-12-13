//! Тесты эха объектива: инварианты фокусного расстояния и совместимость формата записи.

use super::*;
use crate::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use crate::frame_passport::{CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta};
use crate::three_a::{RequestOrigin, ThreeAResultState};
use std::time::Duration;

/// Покадровые метаданные ровно так, как их записывал формат серий ДО появления эха объектива
/// (первая строка эталона `v1_series_current` в `raw-series`).
const LEGACY_CAPTURE_JSON: &str = r#"{"state":"paired","result":{"frame_number":100,"sensor_timestamp":5000000000,"exposure_time":{"secs":0,"nanos":8333333},"sensitivity_iso":400,"reported_frame_duration":null,"rolling_shutter_skew":{"secs":0,"nanos":13660000},"three_a":{"af_state":null,"ae_state":null,"lens_state":null,"focus_distance_diopters":null,"scene_flicker":null,"flash":{"mode":null,"state":null},"origin":{"kind":"repeating"},"exposure_stamp":{"state":"lost"}}},"color":{"dynamic_black_level":null,"dynamic_white_level":null,"color_gains":null,"neutral_color_point":null,"noise_profile":null}}"#;

fn legacy_capture(three_a: ThreeAResultState) -> FrameCaptureMeta {
    FrameCaptureMeta::Paired(FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(100),
            sensor_timestamp: Some(SensorTimestamp::from_nanos(5_000_000_000)),
            exposure_time: Some(Duration::from_nanos(8_333_333)),
            sensitivity_iso: Some(400),
            reported_frame_duration: None,
            rolling_shutter_skew: Some(Duration::from_nanos(13_660_000)),
            three_a,
        },
        color: CaptureColorHints::default(),
    })
}

#[test]
fn focal_length_accepts_only_finite_positive_millimeters() {
    assert_eq!(FocalLengthMm::new(5.59).map(FocalLengthMm::millimeters), Some(5.59));
    for unusable in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(FocalLengthMm::new(unusable), None, "значение {unusable}");
    }
}

#[test]
fn focal_length_in_a_record_cannot_be_zero_or_negative() {
    let restored: Result<FocalLengthMm, _> = serde_json::from_str("5.59");
    assert_eq!(restored.map(FocalLengthMm::millimeters).ok(), Some(5.59));
    assert!(serde_json::from_str::<FocalLengthMm>("0.0").is_err());
    assert!(serde_json::from_str::<FocalLengthMm>("-2.5").is_err());
}

#[test]
fn record_without_lens_echo_stays_byte_for_byte_what_it_was() {
    let unreported = legacy_capture(ThreeAResultState::unreported(RequestOrigin::Repeating));
    assert_eq!(
        serde_json::to_string(&unreported).expect("запись"),
        LEGACY_CAPTURE_JSON,
        "пустое эхо не должно менять существующую запись"
    );
}

#[test]
fn legacy_record_reads_back_with_an_empty_lens_echo() {
    let restored: FrameCaptureMeta = serde_json::from_str(LEGACY_CAPTURE_JSON).expect("чтение старой записи");
    assert_eq!(
        restored,
        legacy_capture(ThreeAResultState::unreported(RequestOrigin::Repeating))
    );
    let details = restored.details().expect("пара собрана");
    assert!(details.result.three_a.lens_echo.is_unreported());
}

#[test]
fn reported_lens_echo_roundtrips_and_writes_only_present_values() {
    let full = LensResultEcho {
        optical_stabilization: Some(OpticalStabilizationEcho::On),
        focal_length: FocalLengthMm::new(5.59),
    };
    let json = serde_json::to_value(full).expect("запись");
    assert_eq!(
        json,
        serde_json::json!({"optical_stabilization": "on", "focal_length": 5.59_f32})
    );
    assert_eq!(serde_json::from_value::<LensResultEcho>(json).expect("чтение"), full);

    let only_mode = LensResultEcho {
        optical_stabilization: Some(OpticalStabilizationEcho::Other(7)),
        focal_length: None,
    };
    let json = serde_json::to_value(only_mode).expect("запись");
    assert_eq!(json, serde_json::json!({"optical_stabilization": {"other": 7}}));
    assert_eq!(
        serde_json::from_value::<LensResultEcho>(json).expect("чтение"),
        only_mode
    );
}

#[test]
fn lens_echo_survives_a_full_capture_roundtrip() {
    let mut three_a = ThreeAResultState::unreported(RequestOrigin::Repeating);
    three_a.lens_echo = LensResultEcho {
        optical_stabilization: Some(OpticalStabilizationEcho::Off),
        focal_length: FocalLengthMm::new(2.59),
    };
    let capture = legacy_capture(three_a);
    let restored: FrameCaptureMeta =
        serde_json::from_str(&serde_json::to_string(&capture).expect("запись")).expect("чтение");
    assert_eq!(restored, capture);
}

#[test]
fn unreported_echo_is_the_only_one_reported_as_unreported() {
    assert!(LensResultEcho::default().is_unreported());
    assert!(LensResultEcho::UNREPORTED.is_unreported());
    let with_mode = LensResultEcho {
        optical_stabilization: Some(OpticalStabilizationEcho::Off),
        ..LensResultEcho::UNREPORTED
    };
    assert!(
        !with_mode.is_unreported(),
        "режим «выключено» — это не «ничего не сообщено»"
    );
}
