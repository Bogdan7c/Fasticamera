//! Тесты профиля экрана: настоящий файл репозитория и все виды отказов проверки.

use shell_contract::edge_insets::ScreenEdge;

use super::*;
use crate::test_support::TempDir;

/// Правильный профиль; тесты правят в нём одну строку.
fn profile_json(width: u32, height: u32, safe_top: u32) -> String {
    format!(
        r#"{{
  "schema": "fasticamera.phone-screen/1",
  "device": {{"manufacturer": "Acme", "model": "X1"}},
  "width_px": {width}, "height_px": {height},
  "safe_area_px": {{"left": 0, "top": {safe_top}, "right": 0, "bottom": 10}},
  "system_gesture_zones_px": {{"left": 0, "top": 0, "right": 0, "bottom": 0}},
  "provenance": {{"note": "любой свободный текст", "any": [1, 2, 3]}}
}}"#
    )
}

#[test]
fn repository_screen_json_is_the_owner_phone() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../device-profiles/oneplus-cph2447/screen.json");

    let profile = PhoneScreenProfile::load(&path).expect("файл репозитория проходит проверку");

    assert_eq!(
        profile.surface_size(),
        SurfaceSize {
            width_px: 1080,
            height_px: 2412
        }
    );
    assert_eq!(profile.safe_area().thickness_px(ScreenEdge::Top), 156);
    assert_eq!(profile.safe_area().thickness_px(ScreenEdge::Bottom), 132);
    assert_eq!(profile.safe_area().thickness_px(ScreenEdge::Left), 0);
    assert!(profile.system_gesture_zones().is_none());
    assert_eq!(profile.device_label(), "OnePlus CPH2447");
}

#[test]
fn valid_profile_exposes_its_numbers() {
    let profile = PhoneScreenProfile::from_json(&profile_json(500, 1200, 40)).expect("профиль");
    assert_eq!(
        profile.surface_size(),
        SurfaceSize {
            width_px: 500,
            height_px: 1200
        }
    );
    assert_eq!(profile.safe_area().thickness_px(ScreenEdge::Top), 40);
}

#[test]
fn wrong_schema_is_refused_with_both_versions_named() {
    let text = profile_json(500, 1200, 0).replace("phone-screen/1", "phone-screen/2");
    let error = PhoneScreenProfile::from_json(&text).expect_err("версия чужая");
    assert!(matches!(&error, ScreenProfileError::UnsupportedSchema { found, .. } if found.ends_with("/2")));
}

#[test]
fn zero_sides_are_refused() {
    for (width, height) in [(0, 2000), (1000, 0)] {
        let error = PhoneScreenProfile::from_json(&profile_json(width, height, 0)).expect_err("пустой экран");
        assert!(
            matches!(error, ScreenProfileError::EmptySize { .. }),
            "{width}x{height}"
        );
    }
}

#[test]
fn screens_too_wide_for_the_layout_are_refused_including_the_exact_two_to_one() {
    for (width, height) in [(1080, 1000), (1080, 2160), (1000, 2000)] {
        let error = PhoneScreenProfile::from_json(&profile_json(width, height, 0)).expect_err("слишком широкий");
        assert!(matches!(error, ScreenProfileError::TooWide { .. }), "{width}x{height}");
    }
    assert!(
        PhoneScreenProfile::from_json(&profile_json(1000, 2002, 0)).is_ok(),
        "чуть выше порога проходит"
    );
}

#[test]
fn insets_that_swallow_the_screen_are_refused() {
    let error = PhoneScreenProfile::from_json(&profile_json(1000, 2400, 2395)).expect_err("полосы съели экран");
    assert!(matches!(
        error,
        ScreenProfileError::InsetsDoNotFit {
            sum_px: 2405,
            side_px: 2400,
            ..
        }
    ));
}

#[test]
fn unknown_field_and_negative_inset_are_parse_errors() {
    let extra = profile_json(500, 1200, 0).replace("\"width_px\"", "\"surprise\": 1, \"width_px\"");
    assert!(matches!(
        PhoneScreenProfile::from_json(&extra),
        Err(ScreenProfileError::Parse(_))
    ));
    let negative = profile_json(500, 1200, 0).replace("\"top\": 0", "\"top\": -5");
    assert!(matches!(
        PhoneScreenProfile::from_json(&negative),
        Err(ScreenProfileError::Parse(_))
    ));
    assert!(matches!(
        PhoneScreenProfile::from_json("not json"),
        Err(ScreenProfileError::Parse(_))
    ));
}

#[test]
fn missing_file_is_a_typed_error_with_the_path() {
    let temp = TempDir::new("profile-missing");
    let missing = temp.path().join("screen.json");
    let error = PhoneScreenProfile::load(&missing).expect_err("файла нет");
    assert!(matches!(&error, ScreenProfileError::Read { path, .. } if path == &missing));
}
