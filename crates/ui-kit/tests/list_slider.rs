#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Строка-ползунок списка: высота, зоны касания (плашка, дорожка, название), обновление на месте.

use ui_core::geometry::{Point, Rect, Vector};
use ui_core::gesture::{GestureData, GestureState};
use ui_core::time::MotionPreference;
use ui_draw::draw_list::DrawItem;
use ui_draw::shape::ShapeGeometry;
use ui_kit::list::{
    AccessoryLayout, GroupPlacement, GroupSpec, ListGroup, RowAccessory, RowEvent, RowOutcome, RowSpec, SliderState,
};
use ui_kit::text_fit::FitOutcome;
use ui_kit::tokens::UiKitTokens;
use ui_kit::view::{PxPerPt, list_group_items};

mod common;
use common::*;

const PAGE_WIDTH_PT: f64 = 440.0;

fn slider_rows(label: &'static str, value: &'static str, fraction: f32) -> Vec<RowSpec<'static>> {
    vec![
        RowSpec {
            label: "Bitrate",
            value: Some("YouTube"),
            accessory: RowAccessory::Chevron,
        },
        RowSpec {
            label,
            value: Some(value),
            accessory: RowAccessory::Slider(SliderState::from_fraction(fraction)),
        },
    ]
}

fn group_of(tokens: &UiKitTokens, rows: &[RowSpec<'_>]) -> ListGroup {
    ListGroup::new(
        &GroupSpec {
            caption: Some("Format"),
            rows,
            footnote: None,
        },
        GroupPlacement::in_page(PAGE_WIDTH_PT, 100.0, &tokens.list),
        &page_env(tokens, MotionPreference::Full),
        ms(0),
    )
    .unwrap()
}

/// Полный тап (касание и отпускание в одной точке) по строке `row`.
fn tap(group: &mut ListGroup, row: usize, point: Point) -> RowOutcome {
    let data = GestureData::Press { position: point };
    group.handle_press(row, GestureState::Began, data).unwrap();
    group.handle_press(row, GestureState::Ended, data).unwrap().outcome
}

struct SliderRects {
    track: Rect,
    track_hit: Rect,
    value_hit: Rect,
}

fn slider_rects(group: &ListGroup, row: usize) -> SliderRects {
    match group.layout().rows[row].accessory {
        AccessoryLayout::Slider {
            track,
            track_hit_rect,
            value_hit_rect,
            ..
        } => SliderRects {
            track,
            track_hit: track_hit_rect,
            value_hit: value_hit_rect,
        },
        other => panic!("строка {row} не ползунок: {other:?}"),
    }
}

/// Центр белой ручки ползунка в pt страницы (по списку рисования).
fn knob_center_x_pt(group: &ListGroup, tokens: &UiKitTokens) -> f64 {
    let items = list_group_items(
        group.layout(),
        &group.visuals(ms(0)),
        tokens,
        PxPerPt::new(PX_PER_PT).unwrap(),
    )
    .unwrap();
    let knob = items
        .iter()
        .find_map(|item| match item {
            DrawItem::Shape(shape)
                if matches!(shape.geometry, ShapeGeometry::Circle { .. }) && shape.fill == tokens.list.slider_knob =>
            {
                Some(shape.transform.tx)
            }
            _ => None,
        })
        .expect("ручка ползунка должна рисоваться");
    f64::from(knob) / f64::from(PX_PER_PT)
}

#[test]
fn slider_row_is_taller_and_its_track_band_sits_below_the_label_band() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let group = group_of(&tokens, &rows);
    let frames = group.row_frames();
    assert!((frames[0].size.height - tokens.list.row_height_pt).abs() < 1e-6);
    assert!((frames[1].size.height - tokens.list.slider_row_height_pt).abs() < 1e-6);

    let rects = slider_rects(&group, 1);
    let label_center_y = group.layout().rows[1].label.center_y_pt;
    assert!(
        rects.track_hit.min_y() > label_center_y,
        "полоса дорожки не должна захватывать название: {:?} vs {label_center_y}",
        rects.track_hit
    );
    assert!(
        rects.track_hit.contains(rects.track.center()),
        "дорожка внутри своей полосы касания"
    );
    assert!(
        rects.track_hit.max_y() <= frames[1].max_y() + 1e-9,
        "полоса не вылезает из строки"
    );
}

#[test]
fn tapping_the_value_pill_asks_for_the_keyboard_and_tapping_the_track_reports_the_fraction() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let mut group = group_of(&tokens, &rows);
    let rects = slider_rects(&group, 1);

    assert_eq!(
        tap(&mut group, 1, rects.value_hit.center()),
        RowOutcome::Event(RowEvent::SliderValueTapped)
    );
    let three_quarters = Point::new(
        rects.track.min_x() + rects.track.size.width * 0.75,
        rects.track.center().y,
    );
    match tap(&mut group, 1, three_quarters) {
        RowOutcome::Event(RowEvent::SliderChanged { fraction }) => {
            assert!((fraction - 0.75).abs() < 1e-3, "fraction={fraction}");
        }
        other => panic!("ожидали SliderChanged, получили {other:?}"),
    }
}

#[test]
fn tapping_the_slider_label_changes_nothing() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let mut group = group_of(&tokens, &rows);
    let label = &group.layout().rows[1].label;
    // Середина названия: левее плашки значения и выше полосы дорожки.
    let on_label = Point::new(label.left_pt + label.line.width_pt * 0.5, label.center_y_pt);

    assert_eq!(tap(&mut group, 1, on_label), RowOutcome::Unchanged);
    assert_eq!(group.slider_row_at(on_label), None, "пан с названия не берёт дорожку");
    let AccessoryLayout::Slider { state, .. } = group.layout().rows[1].accessory else {
        unreachable!();
    };
    assert_eq!(state, SliderState::from_fraction(0.25), "значение строки не тронуто");
}

#[test]
fn drag_start_is_accepted_only_on_the_track_band_and_fraction_clamps_at_the_ends() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let group = group_of(&tokens, &rows);
    let rects = slider_rects(&group, 1);
    let frames = group.row_frames();

    assert_eq!(group.slider_row_at(rects.track.center()), Some(1));
    assert_eq!(group.slider_row_at(frames[0].center()), None);
    assert!((group.slider_fraction_for_x(1, rects.track.min_x() - 40.0).unwrap() - 0.0).abs() < 1e-6);
    assert!((group.slider_fraction_for_x(1, rects.track.max_x() + 40.0).unwrap() - 1.0).abs() < 1e-6);
}

#[test]
fn scrolling_moves_the_track_band_and_the_value_hit_area_together() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let mut group = group_of(&tokens, &rows);
    let before = slider_rects(&group, 1);
    group.translate(Vector { dx: 0.0, dy: -20.0 }).unwrap();
    let after = slider_rects(&group, 1);
    assert!((after.track.min_y() - (before.track.min_y() - 20.0)).abs() < 1e-6);
    assert!((after.track_hit.min_y() - (before.track_hit.min_y() - 20.0)).abs() < 1e-6);
    assert!((after.value_hit.min_y() - (before.value_hit.min_y() - 20.0)).abs() < 1e-6);
}

#[test]
fn update_in_place_shows_the_new_value_text_and_moves_the_knob() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let mut group = group_of(&tokens, &rows);
    let track = slider_rects(&group, 1).track;
    let knob_before = knob_center_x_pt(&group, &tokens);
    assert!((knob_before - (track.min_x() + track.size.width * 0.25)).abs() < 0.5);

    group
        .update_slider_row_in_place(
            1,
            &RowSpec {
                label: "Manual bitrate",
                value: Some("120 Mbps"),
                accessory: RowAccessory::Slider(SliderState::from_fraction(0.6)),
            },
            &page_env(&tokens, MotionPreference::Full),
        )
        .unwrap();

    let value = group.layout().rows[1].value.as_ref().expect("значение показано");
    assert_eq!(value.line.text, "120 Mbps");
    let knob_after = knob_center_x_pt(&group, &tokens);
    assert!(
        (knob_after - (track.min_x() + track.size.width * 0.6)).abs() < 0.5,
        "ручка должна встать на 0.6 дорожки: {knob_after} vs {track:?}"
    );
}

#[test]
fn update_in_place_refits_the_label_so_a_longer_value_never_overlaps_it() {
    let tokens = UiKitTokens::default();
    // Длинное название: с коротким значением помещается целиком.
    let long_label = "Stabilization smoothing sensitivity for walking shots";
    let rows = slider_rows(long_label, "5", 0.05);
    let mut group = group_of(&tokens, &rows);
    let short_label_width = group.layout().rows[1].label.line.width_pt;

    let very_long_value = "Maximum value with a much longer suffix 100%";
    group
        .update_slider_row_in_place(
            1,
            &RowSpec {
                label: long_label,
                value: Some(very_long_value),
                accessory: RowAccessory::Slider(SliderState::from_fraction(1.0)),
            },
            &page_env(&tokens, MotionPreference::Full),
        )
        .unwrap();

    let row = &group.layout().rows[1];
    let value = row.value.as_ref().expect("значение показано");
    let label_right = row.label.left_pt + row.label.line.width_pt;
    assert!(
        label_right + tokens.list.value_gap_pt <= value.left_pt + 1e-6,
        "название ({label_right}) наезжает на значение ({})",
        value.left_pt
    );
    assert!(row.label.line.width_pt <= short_label_width + 1e-6);
    assert_ne!(
        row.label.line.outcome,
        FitOutcome::Whole,
        "название ужато под длинное значение"
    );
}

#[test]
fn update_in_place_refuses_a_non_slider_description_and_keeps_the_row() {
    let tokens = UiKitTokens::default();
    let rows = slider_rows("Manual bitrate", "50 Mbps", 0.25);
    let mut group = group_of(&tokens, &rows);
    let before = group.layout().rows[1].clone();
    let error = group
        .update_slider_row_in_place(
            1,
            &RowSpec {
                label: "Manual bitrate",
                value: Some("60 Mbps"),
                accessory: RowAccessory::Chevron,
            },
            &page_env(&tokens, MotionPreference::Full),
        )
        .unwrap_err();
    assert_eq!(error, ui_kit::list::ListError::AccessoryKindChanged);
    assert_eq!(group.layout().rows[1], before);
}
