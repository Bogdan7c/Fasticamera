#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Шапка страницы: область «назад», заголовок по центру и сокращение заголовка, нажатие, вид.

use ui_core::geometry::Point;
use ui_core::gesture::{GestureData, GestureState};
use ui_core::time::MotionPreference;
use ui_draw::draw_list::DrawItem;
use ui_draw::icons::IconId;
use ui_kit::button::{ButtonState, PressOutcome};
use ui_kit::navigation::{HeaderPlacement, HeaderSpec, NavigationError, NavigationHeader};
use ui_kit::text_fit::FitOutcome;
use ui_kit::tokens::UiKitTokens;
use ui_kit::view::{PxPerPt, navigation_header_items};

mod common;
use common::*;

const PAGE_WIDTH_PT: f64 = 440.0;

fn header(tokens: &UiKitTokens, back: &str, title: &str, width: f64) -> Result<NavigationHeader, NavigationError> {
    NavigationHeader::new(
        &HeaderSpec {
            back_label: back,
            title,
        },
        HeaderPlacement {
            top_pt: 54.0,
            width_pt: width,
        },
        &page_env(tokens, MotionPreference::Full),
    )
}

fn press(x: f64, y: f64) -> GestureData {
    GestureData::Press {
        position: Point::new(x, y),
    }
}

#[test]
fn back_hit_region_is_at_least_44_pt_even_for_a_one_letter_label() {
    let tokens = UiKitTokens::default();
    let header = header(&tokens, "A", "Settings", PAGE_WIDTH_PT).unwrap();
    let hit = header.back_frame();
    assert!(hit.size.width >= 44.0 && hit.size.height >= 44.0, "{hit:?}");
    // Область лежит на панели.
    let bar = header.layout().bar;
    assert!(hit.min_y() >= bar.min_y() && hit.max_y() <= bar.max_y() + 1e-9);
}

#[test]
fn title_is_centered_and_untouched_when_it_fits() {
    let tokens = UiKitTokens::default();
    let header = header(&tokens, "Camera", "Settings", PAGE_WIDTH_PT).unwrap();
    let title = &header.layout().title;
    assert_eq!(title.line.text, "Settings");
    assert_eq!(title.line.outcome, FitOutcome::Whole);
    let center = title.left_pt + title.line.width_pt * 0.5;
    assert!((center - PAGE_WIDTH_PT * 0.5).abs() < 1e-9, "центр {center}");
}

#[test]
fn a_long_title_is_cut_and_never_touches_the_back_control() {
    let tokens = UiKitTokens::default();
    let header = header(
        &tokens,
        "Settings",
        "An extremely long page title that would collide with the back button",
        PAGE_WIDTH_PT,
    )
    .unwrap();
    let layout = header.layout();
    assert_eq!(layout.title.line.outcome, FitOutcome::Ellipsized);
    assert!(layout.title.line.text.ends_with('…'));
    assert!(
        layout.title.left_pt >= layout.back_hit.max_x() + tokens.navigation.title_gap_pt - 1e-9,
        "заголовок {} налез на «назад» до {}",
        layout.title.left_pt,
        layout.back_hit.max_x()
    );
    let right = layout.title.left_pt + layout.title.line.width_pt;
    assert!(right <= PAGE_WIDTH_PT, "заголовок вышел за страницу");
    // Остаётся по центру.
    assert!((layout.title.left_pt + layout.title.line.width_pt * 0.5 - PAGE_WIDTH_PT * 0.5).abs() < 1e-9);
}

#[test]
fn on_a_very_narrow_page_the_title_disappears_instead_of_overlapping() {
    let tokens = UiKitTokens::default();
    let header = header(&tokens, "Camera", "Settings", 120.0).unwrap();
    let title = &header.layout().title;
    assert_eq!(title.line.outcome, FitOutcome::NoRoom);
    assert!(title.line.text.is_empty());
}

#[test]
fn back_press_activates_only_on_release_inside_and_cancels_when_sliding_out() {
    let tokens = UiKitTokens::default();
    let mut header = header(&tokens, "Camera", "Settings", PAGE_WIDTH_PT).unwrap();
    let inside = header.back_frame().center();
    assert_eq!(
        header
            .handle_back_press(GestureState::Began, press(inside.x, inside.y))
            .unwrap(),
        PressOutcome::StateChanged(ButtonState::Pressed)
    );
    assert_eq!(header.back_state(), ButtonState::Pressed);
    assert_eq!(
        header
            .handle_back_press(GestureState::Ended, press(inside.x, inside.y))
            .unwrap(),
        PressOutcome::Activated
    );
    // Увёл палец на заголовок: отпускание ничего не делает.
    header
        .handle_back_press(GestureState::Began, press(inside.x, inside.y))
        .unwrap();
    assert_eq!(
        header
            .handle_back_press(GestureState::Changed, press(300.0, inside.y))
            .unwrap(),
        PressOutcome::StateChanged(ButtonState::Normal)
    );
    assert_eq!(
        header
            .handle_back_press(GestureState::Ended, press(300.0, inside.y))
            .unwrap(),
        PressOutcome::Unchanged
    );
}

#[test]
fn view_draws_an_accent_chevron_label_and_a_white_title_and_dims_when_pressed() {
    let tokens = UiKitTokens::default();
    let header = header(&tokens, "Camera", "Settings", PAGE_WIDTH_PT).unwrap();
    let scale = PxPerPt::new(PX_PER_PT).unwrap();
    let normal = navigation_header_items(header.layout(), ButtonState::Normal, &tokens, scale).unwrap();
    let accent = tokens.colors.focus_yellow;
    let icons: Vec<_> = normal
        .iter()
        .filter_map(|item| match item {
            DrawItem::Icon(icon) => Some(icon),
            _ => None,
        })
        .collect();
    assert_eq!(icons.len(), 1);
    assert_eq!((icons[0].icon, icons[0].color), (IconId::ChevronLeft, accent));
    let texts: Vec<_> = normal
        .iter()
        .filter_map(|item| match item {
            DrawItem::Text(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 2, "подпись «назад» и заголовок");
    assert_eq!(texts[0].color, accent);
    assert_eq!(texts[1].color, tokens.colors.text_primary);
    assert_eq!(texts[0].opacity.get(), 1.0);

    let pressed = navigation_header_items(header.layout(), ButtonState::Pressed, &tokens, scale).unwrap();
    let dimmed = pressed
        .iter()
        .find_map(|item| match item {
            DrawItem::Text(text) if text.color == accent => Some(text.opacity.get()),
            _ => None,
        })
        .unwrap();
    assert_eq!(dimmed, tokens.navigation.back_pressed_opacity);
}

#[test]
fn unsupported_glyph_and_bad_placement_are_errors() {
    let tokens = UiKitTokens::default();
    assert!(matches!(
        header(&tokens, "日本", "Settings", PAGE_WIDTH_PT),
        Err(NavigationError::View(_))
    ));
    assert!(matches!(
        header(&tokens, "Camera", "Settings", 0.0),
        Err(NavigationError::InvalidPlacement { .. })
    ));
    assert!(matches!(
        header(&tokens, "Camera", "Settings", f64::NAN),
        Err(NavigationError::InvalidPlacement { .. })
    ));
}
