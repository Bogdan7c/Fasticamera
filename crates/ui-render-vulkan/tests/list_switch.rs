//! Группа списка `ui-kit` на настоящем рендере: переключатель «вкл» — акцентный жёлтый с белым ползунком справа,
//! «выкл» — серая дорожка без жёлтого с белым ползунком слева. Проверяются пиксели кадра, а не список рисования.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use gpu_vulkan::color_target::ColorTargetFormat;
use gpu_vulkan::test_pattern::SurfaceTransform;
use shell_contract::clock::MonotonicNanos;
use support::{Rig, assert_no_validation_errors, empty_list, gpu_context_or_skip, pixel};
use ui_core::geometry::Rect;
use ui_core::time::MotionPreference;
use ui_draw::color::DisplayColor;
use ui_kit::environment::{ElementEnvironment, PageEnvironment};
use ui_kit::list::{AccessoryLayout, GroupPlacement, GroupSpec, ListGroup, RowAccessory, RowSpec, SwitchState};
use ui_kit::tokens::UiKitTokens;
use ui_kit::view::{PxPerPt, list_group_items};
use ui_render_vulkan::BackdropInput;

const PX_PER_PT: f32 = 2.0;
const PAGE_WIDTH_PT: f64 = 440.0;
const PAGE_HEIGHT_PT: f64 = 170.0;
const ABSENT: BackdropInput<'static> = BackdropInput::Absent {
    fill: DisplayColor::BLACK,
};

/// Кадр группы из двух строк с переключателем во второй; возвращает пиксели и дорожку переключателя (pt).
fn render_group(switch: SwitchState) -> (Vec<[f32; 4]>, Rect) {
    let tokens = UiKitTokens::default();
    let scale = PxPerPt::new(PX_PER_PT).unwrap();
    let environment = PageEnvironment {
        element: ElementEnvironment {
            tokens: &tokens,
            motion: MotionPreference::Full,
            viewport_extent_points: PAGE_HEIGHT_PT,
        },
        scale,
    };
    let rows = [
        RowSpec {
            label: "Format",
            value: Some("HEIF"),
            accessory: RowAccessory::Chevron,
        },
        RowSpec {
            label: "Mirror front camera",
            value: None,
            accessory: RowAccessory::Switch(switch),
        },
    ];
    let spec = GroupSpec {
        caption: Some("Photo"),
        rows: &rows,
        footnote: None,
    };
    let now = MonotonicNanos::from_nanos(0);
    let group = ListGroup::new(
        &spec,
        GroupPlacement::in_page(PAGE_WIDTH_PT, 20.0, &tokens.list),
        &environment,
        now,
    )
    .unwrap();
    let AccessoryLayout::Switch { track, .. } = group.layout().rows[1].accessory else {
        panic!("во второй строке переключатель");
    };
    let mut list = empty_list();
    list.items = list_group_items(group.layout(), &group.visuals(now), &tokens, scale).unwrap();

    let Some(context) = gpu_context_or_skip() else {
        return (Vec::new(), track);
    };
    let mut rig = Rig::new(
        &context,
        (
            (PAGE_WIDTH_PT as f32 * PX_PER_PT) as u32,
            (PAGE_HEIGHT_PT as f32 * PX_PER_PT) as u32,
        ),
        SurfaceTransform::Identity,
        ColorTargetFormat::Rgba8Unorm,
    );
    let (_, pixels) = rig.render(&list, ABSENT);
    assert_no_validation_errors(&context);
    (pixels, track)
}

fn at(pixels: &[[f32; 4]], x_pt: f64, y_pt: f64) -> [f32; 4] {
    pixel(
        pixels,
        (PAGE_WIDTH_PT as f32 * PX_PER_PT) as u32,
        (x_pt as f32 * PX_PER_PT) as u32,
        (y_pt as f32 * PX_PER_PT) as u32,
    )
}

fn is_accent(color: [f32; 4]) -> bool {
    color[0] > 0.9 && (0.7..0.9).contains(&color[1]) && color[2] < 0.25
}

fn is_white(color: [f32; 4]) -> bool {
    color[0] > 0.9 && color[1] > 0.9 && color[2] > 0.9
}

#[test]
fn switch_on_renders_an_accent_track_with_the_knob_on_the_right() {
    let (pixels, track) = render_group(SwitchState::On);
    if pixels.is_empty() {
        return; // нет GPU: тест пропущен самим стендом
    }
    let y = track.center().y;
    let left_of_knob = at(&pixels, track.min_x() + 8.0, y);
    assert!(
        is_accent(left_of_knob),
        "дорожка «вкл» должна быть жёлтой: {left_of_knob:?}"
    );
    let knob = at(&pixels, track.max_x() - 15.0, y);
    assert!(is_white(knob), "ползунок справа белый: {knob:?}");
}

#[test]
fn switch_off_renders_a_grey_track_without_accent_and_the_knob_on_the_left() {
    let (pixels, track) = render_group(SwitchState::Off);
    if pixels.is_empty() {
        return;
    }
    let y = track.center().y;
    let right_of_knob = at(&pixels, track.max_x() - 8.0, y);
    assert!(!is_accent(right_of_knob), "в «выкл» жёлтого нет: {right_of_knob:?}");
    assert!(
        (right_of_knob[0] - right_of_knob[2]).abs() < 0.1,
        "дорожка «выкл» серая, не цветная: {right_of_knob:?}"
    );
    let knob = at(&pixels, track.min_x() + 15.0, y);
    assert!(is_white(knob), "ползунок слева белый: {knob:?}");
    // Во всей области дорожки нет ни одного жёлтого пикселя.
    let mut accent_pixels = 0;
    let mut x = track.min_x();
    while x < track.max_x() {
        if is_accent(at(&pixels, x, y)) {
            accent_pixels += 1;
        }
        x += 0.5;
    }
    assert_eq!(accent_pixels, 0);
}
