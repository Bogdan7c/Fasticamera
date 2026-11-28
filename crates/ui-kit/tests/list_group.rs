#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Группа списка: раскладка, области касания, события строк, переключатель, прокрутка, вид.

use ui_core::geometry::{Point, Vector};
use ui_core::gesture::{GestureData, GestureState};
use ui_core::time::MotionPreference;
use ui_draw::color::DisplayColor;
use ui_draw::draw_list::DrawItem;
use ui_draw::icons::IconId;
use ui_kit::button::ButtonState;
use ui_kit::list::{
    CheckState, GroupLayout, GroupPlacement, GroupSpec, ListError, ListGroup, RowAccessory, RowEvent, RowOutcome,
    RowSpec, SwitchState,
};
use ui_kit::text_fit::FitOutcome;
use ui_kit::tokens::UiKitTokens;
use ui_kit::view::{PxPerPt, list_group_items};

mod common;
use common::*;

const PAGE_WIDTH_PT: f64 = 440.0;
const FOOTNOTE: &str =
    "Applies from the next shot. Changing the format also changes the file extension of every new photo.";

fn rows() -> Vec<RowSpec<'static>> {
    vec![
        RowSpec {
            label: "Format",
            value: Some("HEIF"),
            accessory: RowAccessory::Chevron,
        },
        RowSpec {
            label: "HEIF quality",
            value: Some("95"),
            accessory: RowAccessory::Chevron,
        },
        RowSpec {
            label: "Mirror front camera",
            value: None,
            accessory: RowAccessory::Switch(SwitchState::Off),
        },
    ]
}

fn placement(tokens: &UiKitTokens) -> GroupPlacement {
    GroupPlacement::in_page(PAGE_WIDTH_PT, 100.0, &tokens.list)
}

fn group_with(tokens: &UiKitTokens, spec: &GroupSpec<'_>) -> ListGroup {
    ListGroup::new(
        spec,
        placement(tokens),
        &page_env(tokens, MotionPreference::Full),
        ms(0),
    )
    .unwrap()
}

fn full_spec<'a>(rows: &'a [RowSpec<'a>]) -> GroupSpec<'a> {
    GroupSpec {
        caption: Some("Photo"),
        rows,
        footnote: Some(FOOTNOTE),
    }
}

fn press(point: Point) -> GestureData {
    GestureData::Press { position: point }
}

#[test]
fn layout_has_one_separator_less_than_rows_and_rows_tile_the_card_without_overlap() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let group = group_with(&tokens, &full_spec(&rows));
    let layout = group.layout();
    assert_eq!(layout.rows.len(), 3);
    assert_eq!(layout.separators.len(), 2);
    let frames = group.row_frames();
    for frame in &frames {
        assert!(frame.size.height >= 44.0, "строка ниже цели касания: {frame:?}");
    }
    for pair in frames.windows(2) {
        // Строки встык: низ одной — верх следующей, без нахлёста и зазора.
        assert!((pair[0].max_y() - pair[1].min_y()).abs() < 1e-9);
    }
    assert_eq!(frames[0].min_y(), layout.card.min_y());
    assert_eq!(frames[2].max_y(), layout.card.max_y());
    // Точка на границе строк принадлежит ровно одной (нижней), точки внутри — своей.
    let boundary = Point::new(200.0, frames[1].min_y());
    assert_eq!(group.row_index_at(boundary), Some(1));
    for (index, frame) in frames.iter().enumerate() {
        assert_eq!(group.row_index_at(frame.center()), Some(index));
    }
    assert_eq!(group.row_index_at(Point::new(200.0, layout.card.min_y() - 1.0)), None);
    // Разделитель с отступом слева, внутри нижней границы своей строки.
    let first = layout.separators[0];
    assert_eq!(first.min_x(), layout.card.min_x() + tokens.list.separator_inset_pt);
    assert_eq!(first.max_x(), layout.card.max_x());
    assert_eq!(first.max_y(), frames[0].max_y());
}

#[test]
fn caption_is_uppercase_above_the_card_and_height_follows_the_wrapped_footnote() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let with_long = group_with(&tokens, &full_spec(&rows));
    let layout = with_long.layout();
    let caption = layout.caption.as_ref().unwrap();
    assert_eq!(caption.line.text, "PHOTO");
    assert!(caption.center_y_pt < layout.card.min_y());
    assert!(
        layout.footnote.len() >= 2,
        "пояснение должно переноситься: {}",
        layout.footnote.len()
    );
    let card_width = layout.card.size.width - 2.0 * tokens.list.caption_inset_pt;
    for line in &layout.footnote {
        assert!(line.line.width_pt <= card_width);
        assert!(line.center_y_pt > layout.card.max_y());
    }
    let list = &tokens.list;
    let expected = list.caption_line_height_pt
        + list.caption_gap_pt
        + 3.0 * list.row_height_pt
        + list.footnote_gap_pt
        + layout.footnote.len() as f64 * list.footnote_line_height_pt;
    assert!(
        (with_long.height_pt() - expected).abs() < 1e-9,
        "{} != {expected}",
        with_long.height_pt()
    );

    let short_spec = GroupSpec {
        footnote: Some("Short."),
        ..full_spec(&rows)
    };
    let with_short = group_with(&tokens, &short_spec);
    assert_eq!(with_short.layout().footnote.len(), 1);
    let extra_lines = (layout.footnote.len() - 1) as f64;
    assert!((with_long.height_pt() - with_short.height_pt() - extra_lines * list.footnote_line_height_pt).abs() < 1e-9);

    let bare = group_with(
        &tokens,
        &GroupSpec {
            caption: None,
            rows: &rows,
            footnote: None,
        },
    );
    assert_eq!(bare.height_pt(), 3.0 * list.row_height_pt);
    assert!(bare.layout().caption.is_none() && bare.layout().footnote.is_empty());
}

#[test]
fn value_sits_before_the_chevron_and_a_long_label_is_cut_without_touching_it() {
    let tokens = UiKitTokens::default();
    let long_rows = [RowSpec {
        label: "An extremely long setting name that does not fit the row at all",
        value: Some("Take from phone"),
        accessory: RowAccessory::Chevron,
    }];
    let group = group_with(
        &tokens,
        &GroupSpec {
            caption: None,
            rows: &long_rows,
            footnote: None,
        },
    );
    let row = &group.layout().rows[0];
    let value = row.value.as_ref().unwrap();
    assert_eq!(
        (value.line.text.as_str(), value.line.outcome),
        ("Take from phone", FitOutcome::Whole)
    );
    assert_eq!(row.label.line.outcome, FitOutcome::Ellipsized);
    let ui_kit::list::AccessoryLayout::Chevron { frame: chevron } = row.accessory else {
        panic!("ожидали «›»");
    };
    assert!((value.left_pt + value.line.width_pt - (chevron.min_x() - tokens.list.chevron_gap_pt)).abs() < 1e-9);
    let label_right = row.label.left_pt + row.label.line.width_pt;
    assert!(
        label_right + tokens.list.value_gap_pt <= value.left_pt + 1e-9,
        "название налезло на значение"
    );
    // Шеврон лежит внутри карточки.
    assert!(chevron.max_x() <= row.frame.max_x());
}

#[test]
fn tapping_row_n_activates_only_row_n_and_only_its_highlight_changes() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    let target = group.row_frames()[1].center();
    let began = group.handle_press(1, GestureState::Began, press(target)).unwrap();
    assert_eq!(
        (began.row, began.outcome),
        (1, RowOutcome::HighlightChanged(ButtonState::Pressed))
    );
    let highlights: Vec<ButtonState> = group.visuals(ms(0)).iter().map(|visual| visual.highlight).collect();
    assert_eq!(
        highlights,
        [ButtonState::Normal, ButtonState::Pressed, ButtonState::Normal]
    );
    let ended = group.handle_press(1, GestureState::Ended, press(target)).unwrap();
    assert_eq!((ended.row, ended.outcome), (1, RowOutcome::Event(RowEvent::Activated)));
    assert!(
        group
            .visuals(ms(0))
            .iter()
            .all(|visual| visual.highlight == ButtonState::Normal)
    );
}

#[test]
fn sliding_out_before_release_cancels_the_activation() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    let frame = group.row_frames()[0];
    group
        .handle_press(0, GestureState::Began, press(frame.center()))
        .unwrap();
    let far_below = Point::new(frame.center().x, frame.max_y() + 60.0);
    let moved = group.handle_press(0, GestureState::Changed, press(far_below)).unwrap();
    assert_eq!(moved.outcome, RowOutcome::HighlightChanged(ButtonState::Normal));
    let released = group.handle_press(0, GestureState::Ended, press(far_below)).unwrap();
    assert_eq!(released.outcome, RowOutcome::Unchanged);
    // Системная отмена: подсветка снята, события нет.
    group
        .handle_press(0, GestureState::Began, press(frame.center()))
        .unwrap();
    let cancelled = group
        .handle_press(0, GestureState::Cancelled, press(frame.center()))
        .unwrap();
    assert_eq!(cancelled.outcome, RowOutcome::HighlightChanged(ButtonState::Normal));
}

#[test]
fn a_tap_anywhere_on_a_switch_row_asks_to_toggle_and_the_knob_moves_only_after_confirmation() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    let frame = group.row_frames()[2];
    // Тап у левого края строки, далеко от самого переключателя.
    let far_from_switch = Point::new(frame.min_x() + 20.0, frame.center().y);
    group
        .handle_press(2, GestureState::Began, press(far_from_switch))
        .unwrap();
    let ended = group
        .handle_press(2, GestureState::Ended, press(far_from_switch))
        .unwrap();
    assert_eq!(
        ended.outcome,
        RowOutcome::Event(RowEvent::SwitchToggled { to: SwitchState::On })
    );
    // Строка просит, но не решает: пока владелец не подтвердил, ползунок на месте.
    assert_eq!(group.visuals(ms(5000))[2].knob_progress, 0.0);
    group
        .set_row_accessory(2, RowAccessory::Switch(SwitchState::On), ms(1000))
        .unwrap();
    assert!(group.is_animating(ms(1050)));
    assert_eq!(group.visuals(ms(6000))[2].knob_progress, 1.0);
    assert!(!group.is_animating(ms(6000)));
    // Следующий тап просит выключить.
    group
        .handle_press(2, GestureState::Began, press(far_from_switch))
        .unwrap();
    let again = group
        .handle_press(2, GestureState::Ended, press(far_from_switch))
        .unwrap();
    assert_eq!(
        again.outcome,
        RowOutcome::Event(RowEvent::SwitchToggled { to: SwitchState::Off })
    );
    // Раскладка тоже знает новое состояние (вид и механика не расходятся).
    assert!(matches!(
        group.layout().rows[2].accessory,
        ui_kit::list::AccessoryLayout::Switch {
            state: SwitchState::On,
            ..
        }
    ));
}

#[test]
fn programmatic_set_emits_nothing_and_a_kind_change_or_bad_index_is_an_error() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    assert_eq!(
        group.set_row_accessory(0, RowAccessory::Switch(SwitchState::On), ms(0)),
        Err(ListError::AccessoryKindChanged)
    );
    assert_eq!(
        group.layout().rows[0].accessory,
        group_with(&tokens, &full_spec(&rows)).layout().rows[0].accessory
    );
    assert_eq!(
        group.set_row_accessory(7, RowAccessory::Chevron, ms(0)),
        Err(ListError::RowOutOfRange { index: 7, len: 3 })
    );
    let missing = group.handle_press(9, GestureState::Began, press(Point::new(0.0, 0.0)));
    assert!(matches!(missing, Err(ListError::RowOutOfRange { index: 9, len: 3 })));
    // Нажатие без данных `Press` — ошибка механики, а не молчаливый «ничего».
    let wrong = group.handle_press(
        0,
        GestureState::Began,
        GestureData::Tap {
            position: Point::new(0.0, 0.0),
            tap_count: 1,
        },
    );
    assert!(matches!(wrong, Err(ListError::Button(_))), "{wrong:?}");
}

#[test]
fn invalid_groups_are_errors() {
    let tokens = UiKitTokens::default();
    let env = page_env(&tokens, MotionPreference::Full);
    let empty = GroupSpec {
        caption: None,
        rows: &[],
        footnote: None,
    };
    assert_eq!(
        GroupLayout::compute(&empty, placement(&tokens), &env).unwrap_err(),
        ListError::EmptyGroup
    );
    let rows = rows();
    let narrow = GroupPlacement {
        width_pt: 20.0,
        ..placement(&tokens)
    };
    assert!(matches!(
        GroupLayout::compute(&full_spec(&rows), narrow, &env),
        Err(ListError::WidthTooNarrow { .. })
    ));
    let nan = GroupPlacement {
        width_pt: f64::NAN,
        ..placement(&tokens)
    };
    assert_eq!(
        GroupLayout::compute(&full_spec(&rows), nan, &env).unwrap_err(),
        ListError::NonFinitePlacement
    );
    let bad_label = [RowSpec {
        label: "日本語",
        value: None,
        accessory: RowAccessory::None,
    }];
    let spec = GroupSpec {
        caption: None,
        rows: &bad_label,
        footnote: None,
    };
    assert!(matches!(
        GroupLayout::compute(&spec, placement(&tokens), &env),
        Err(ListError::View(_))
    ));
}

#[test]
fn translate_moves_hit_regions_texts_and_the_card_together() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    let before = group.layout().clone();
    let old_center = group.row_frames()[1].center();
    group.translate(Vector::new(0.0, -70.0)).unwrap();
    let after = group.layout();
    assert_eq!(after.card.min_y(), before.card.min_y() - 70.0);
    assert_eq!(after.rows[1].label.center_y_pt, before.rows[1].label.center_y_pt - 70.0);
    assert_eq!(after.footnote[0].center_y_pt, before.footnote[0].center_y_pt - 70.0);
    assert_eq!(group.height_pt(), before.frame.size.height);
    // Касание в новом положении строки попадает в неё же.
    let new_center = Point::new(old_center.x, old_center.y - 70.0);
    assert_eq!(group.row_index_at(new_center), Some(1));
    let ended = {
        group.handle_press(1, GestureState::Began, press(new_center)).unwrap();
        group.handle_press(1, GestureState::Ended, press(new_center)).unwrap()
    };
    assert_eq!(ended.outcome, RowOutcome::Event(RowEvent::Activated));
}

fn items_of(group: &ListGroup, tokens: &UiKitTokens, now_ms: i64) -> Vec<DrawItem> {
    list_group_items(
        group.layout(),
        &group.visuals(ms(now_ms)),
        tokens,
        PxPerPt::new(PX_PER_PT).unwrap(),
    )
    .unwrap()
}

#[test]
fn view_draws_card_separators_texts_and_accessories_in_pixels_of_the_layout() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let group = group_with(&tokens, &full_spec(&rows));
    let items = items_of(&group, &tokens, 0);
    let layout = group.layout();
    // Первая фигура — карточка с ободком ровно на рамке карточки.
    let DrawItem::Shape(card) = &items[0] else {
        panic!("первым идёт карточка")
    };
    assert!(card.stroke.is_some(), "у карточки ободок поверхности");
    assert!((card.transform.tx - layout.card.center().x as f32 * PX_PER_PT).abs() < 1e-3);
    // Разделители: тонкие фигуры высотой в толщину линии; их ровно строк − 1.
    let thin = tokens.list.separator_thickness_pt as f32 * PX_PER_PT;
    let separators = items
        .iter()
        .filter(|item| matches!(item, DrawItem::Shape(shape) if (shape.geometry.extent().height - thin).abs() < 1e-4))
        .count();
    assert_eq!(separators, rows.len() - 1);
    // Тексты: подпись + 3 названия + 2 значения + строки пояснения.
    let texts = items.iter().filter(|item| matches!(item, DrawItem::Text(_))).count();
    assert_eq!(texts, 1 + 3 + 2 + layout.footnote.len());
    // Две «›».
    let chevrons = items
        .iter()
        .filter(|item| matches!(item, DrawItem::Icon(icon) if icon.icon == IconId::ChevronRight))
        .count();
    assert_eq!(chevrons, 2);
}

#[test]
fn view_switch_track_is_accent_when_on_grey_when_off_and_checkmark_only_when_checked() {
    let tokens = UiKitTokens::default();
    let accent = tokens.colors.focus_yellow;
    let track_color = |group: &ListGroup, now_ms: i64| -> DisplayColor {
        items_of(group, &tokens, now_ms)
            .iter()
            .find_map(|item| match item {
                DrawItem::Shape(shape) if matches!(shape.geometry, ui_draw::shape::ShapeGeometry::Capsule { .. }) => {
                    Some(shape.fill)
                }
                _ => None,
            })
            .unwrap()
    };
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    assert_eq!(track_color(&group, 0), tokens.list.switch_track_off);
    group
        .set_row_accessory(2, RowAccessory::Switch(SwitchState::On), ms(0))
        .unwrap();
    let mid = track_color(&group, 60);
    assert!(
        mid != accent && mid != tokens.list.switch_track_off,
        "по пути цвет промежуточный: {mid:?}"
    );
    assert_eq!(track_color(&group, 6000), accent);

    let check_rows = [
        RowSpec {
            label: "Off",
            value: None,
            accessory: RowAccessory::Check(CheckState::Checked),
        },
        RowSpec {
            label: "50 Hz",
            value: None,
            accessory: RowAccessory::Check(CheckState::Unchecked),
        },
    ];
    let checks = group_with(
        &tokens,
        &GroupSpec {
            caption: None,
            rows: &check_rows,
            footnote: None,
        },
    );
    let icons: Vec<_> = items_of(&checks, &tokens, 0)
        .into_iter()
        .filter_map(|item| match item {
            DrawItem::Icon(icon) => Some(icon),
            _ => None,
        })
        .collect();
    assert_eq!(icons.len(), 1, "галочка только у выбранного");
    assert_eq!((icons[0].icon, icons[0].color), (IconId::Check, accent));
}

#[test]
fn view_highlights_only_the_pressed_row_clipped_to_its_frame() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let mut group = group_with(&tokens, &full_spec(&rows));
    assert!(
        !items_of(&group, &tokens, 0)
            .iter()
            .any(|item| matches!(item, DrawItem::Clipped(_)))
    );
    let frame = group.row_frames()[0];
    group
        .handle_press(0, GestureState::Began, press(frame.center()))
        .unwrap();
    let clips: Vec<_> = items_of(&group, &tokens, 0)
        .into_iter()
        .filter_map(|item| match item {
            DrawItem::Clipped(group) => Some(group),
            _ => None,
        })
        .collect();
    assert_eq!(clips.len(), 1);
    let rect = clips[0].rect;
    assert_eq!(rect.origin.y, frame.min_y() as f32 * PX_PER_PT);
    assert_eq!(rect.size.height, frame.size.height as f32 * PX_PER_PT);
    let DrawItem::Shape(highlight) = &clips[0].items[0] else {
        panic!("подсветка — фигура")
    };
    assert_eq!(highlight.fill, tokens.list.pressed_highlight);
}

#[test]
fn view_rejects_a_visuals_list_of_the_wrong_length() {
    let tokens = UiKitTokens::default();
    let rows = rows();
    let group = group_with(&tokens, &full_spec(&rows));
    let error = list_group_items(group.layout(), &[], &tokens, PxPerPt::new(PX_PER_PT).unwrap()).unwrap_err();
    assert_eq!(error, ListError::VisualsMismatch { rows: 3, visuals: 0 });
}
