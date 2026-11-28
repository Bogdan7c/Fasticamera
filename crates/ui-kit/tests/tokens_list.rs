#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Токены списка и шапки: значения по умолчанию, serde, проверка бессмысленных чисел.

use ui_draw::color::DisplayColor;
use ui_kit::tokens::{TextRoleKind, TextWeight, TokenError, UiKitTokens};

#[test]
fn defaults_are_valid_and_carry_the_documented_numbers() {
    let tokens = UiKitTokens::default();
    tokens.validate().unwrap();
    let list = &tokens.list;
    assert_eq!(list.row_height_pt, 44.0);
    assert_eq!((list.switch_width_pt, list.switch_height_pt), (51.0, 31.0));
    assert_eq!(list.switch_knob_diameter_pt(), 27.0);
    assert_eq!(list.side_margin_pt, 16.0);
    assert_eq!(tokens.navigation.back_min_hit_pt, 44.0);
    let typography = &tokens.typography;
    assert_eq!(typography.role(TextRoleKind::ListBody).size_pt, 17.0);
    assert_eq!(typography.role(TextRoleKind::ListCaption).size_pt, 13.0);
    assert_eq!(typography.role(TextRoleKind::ListFootnote).size_pt, 13.0);
    let title = typography.role(TextRoleKind::NavigationTitle);
    assert_eq!((title.size_pt, title.weight), (17.0, TextWeight::Semibold));
}

#[test]
fn list_and_navigation_tokens_survive_a_json_round_trip_and_partial_config() {
    let tokens = UiKitTokens::default();
    let restored: UiKitTokens = serde_json::from_str(&serde_json::to_string(&tokens).unwrap()).unwrap();
    assert_eq!(restored, tokens);
    let partial: UiKitTokens =
        serde_json::from_str(r#"{"list":{"row_height_pt":52.0},"navigation":{"title_gap_pt":12.0}}"#).unwrap();
    assert_eq!(partial.list.row_height_pt, 52.0);
    assert_eq!(partial.list.side_margin_pt, tokens.list.side_margin_pt);
    assert_eq!(partial.navigation.title_gap_pt, 12.0);
    assert!(serde_json::from_str::<UiKitTokens>(r#"{"list":{"row_hight_pt":52.0}}"#).is_err());
}

fn list_error(change: impl FnOnce(&mut UiKitTokens)) -> TokenError {
    let mut tokens = UiKitTokens::default();
    change(&mut tokens);
    tokens.validate().unwrap_err()
}

#[test]
fn nonsensical_list_values_are_rejected_by_name() {
    assert!(matches!(
        list_error(|t| t.list.row_height_pt = 0.0),
        TokenError::NonPositiveSize {
            name: "list.row_height_pt",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.list.switch_width_pt = -1.0),
        TokenError::NonPositiveSize {
            name: "list.switch_width_pt",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.list.chevron_size_pt = f64::NAN),
        TokenError::NonPositiveSize {
            name: "list.chevron_size_pt",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.list.side_margin_pt = -4.0),
        TokenError::OutOfRange {
            name: "list.side_margin_pt",
            ..
        }
    ));
    for share in [0.0, 1.0, 1.5] {
        assert!(matches!(
            list_error(|t| t.list.value_max_share = share),
            TokenError::OutOfRange {
                name: "list.value_max_share",
                ..
            }
        ));
    }
    // Ползунок не помещается в дорожку.
    assert!(matches!(
        list_error(|t| t.list.switch_knob_inset_pt = 16.0),
        TokenError::OutOfRange {
            name: "list.switch_knob_inset_pt",
            ..
        }
    ));
    // Дорожка не шире высоты — не «пилюля».
    assert!(matches!(
        list_error(|t| t.list.switch_width_pt = 31.0),
        TokenError::OutOfRange {
            name: "list.switch_width_pt",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.list.separator_color = DisplayColor::new(2.0, 0.0, 0.0, 1.0)),
        TokenError::InvalidColor {
            name: "list.separator_color"
        }
    ));
}

#[test]
fn nonsensical_navigation_and_typography_values_are_rejected() {
    assert!(matches!(
        list_error(|t| t.navigation.back_min_hit_pt = 0.0),
        TokenError::NonPositiveSize {
            name: "navigation.back_min_hit_pt",
            ..
        }
    ));
    // Панель ниже минимальной цели касания: «назад» вылезла бы за неё.
    assert!(matches!(
        list_error(|t| t.navigation.bar_height_pt = 40.0),
        TokenError::OutOfRange {
            name: "navigation.bar_height_pt",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.navigation.back_pressed_opacity = 0.0),
        TokenError::OutOfRange {
            name: "navigation.back_pressed_opacity",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.navigation.back_label_max_share = 1.0),
        TokenError::OutOfRange {
            name: "navigation.back_label_max_share",
            ..
        }
    ));
    assert!(matches!(
        list_error(|t| t.typography.list_body.size_pt = 0.0),
        TokenError::NonPositiveSize {
            name: "typography.list_body",
            ..
        }
    ));
}
