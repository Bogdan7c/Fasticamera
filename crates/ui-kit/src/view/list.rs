//! Вид группы списка: карточка, подсветка, разделители, тексты, аксессуары.
//!
//! # Порядок рисования (снизу вверх)
//! карточка (поверхность с ободком) → подсветка нажатой строки (карточка, обрезанная рамкой строки, чтобы
//! у крайних строк были скруглённые углы) → разделители → подпись, названия, значения, пояснение →
//! аксессуары. Страница непрозрачная, стекла нет.

use ui_core::geometry::Rect;
use ui_draw::color::Opacity;
use ui_draw::draw_list::{ClipGroup, DrawItem, PressState};
use ui_draw::geometry::PxSize;
use ui_draw::icons::IconId;
use ui_draw::scene_bridge::NodePlacementPx;
use ui_draw::transform::Affine2;

use super::glass_surface::GlassShape;
use super::paint::PagePainter;
use super::scale::PxPerPt;
use super::surface_material::{MemberSite, surface_member};
use crate::button::ButtonState;
use crate::list::{AccessoryLayout, CheckState, GroupLayout, ListError, RowVisual};
use crate::tokens::{SurfaceRole, UiKitTokens};

/// Элементы списка рисования для группы. `visuals` — по одному на строку (от `ListGroup::visuals`).
pub fn list_group_items(
    layout: &GroupLayout,
    visuals: &[RowVisual],
    tokens: &UiKitTokens,
    scale: PxPerPt,
) -> Result<Vec<DrawItem>, ListError> {
    if visuals.len() != layout.rows.len() {
        return Err(ListError::VisualsMismatch {
            rows: layout.rows.len(),
            visuals: visuals.len(),
        });
    }
    let list = &tokens.list;
    let paint = PagePainter { scale };
    let mut items = Vec::new();

    items.push(card_item(layout.card, tokens, scale)?);

    // Подсветка нажатой строки: форма карточки, обрезанная рамкой строки (у слайдера плавное перетаскивание без мигания).
    for (row, visual) in layout.rows.iter().zip(visuals) {
        if visual.highlight == ButtonState::Pressed && !matches!(row.accessory, AccessoryLayout::Slider { .. }) {
            items.push(DrawItem::Clipped(ClipGroup {
                rect: paint.rect_px(row.frame),
                items: vec![paint.rounded_rect(layout.card, list.group_corner_radius_pt, list.pressed_highlight)],
            }));
        }
    }
    for separator in &layout.separators {
        items.push(paint.rect(*separator, list.separator_color));
    }

    // У слайдера подложка плашки значения рисуется ДО текста значения, а сам текст красится акцентом.
    for row in &layout.rows {
        if let AccessoryLayout::Slider { value_pill, .. } = row.accessory
            && row.value.is_some()
        {
            items.push(paint.rounded_rect(
                value_pill,
                list.slider_value_pill_corner_radius_pt,
                list.slider_value_pill_bg,
            ));
        }
    }

    let primary = tokens.colors.text_primary;
    let muted = tokens.colors.text_muted;
    let accent = tokens.colors.focus_yellow;
    let texts = layout
        .caption
        .iter()
        .map(|line| (line, muted))
        .chain(layout.footnote.iter().map(|line| (line, muted)))
        .chain(layout.rows.iter().flat_map(|row| {
            let value_color = if matches!(row.accessory, AccessoryLayout::Slider { .. }) {
                accent
            } else {
                muted
            };
            std::iter::once((&row.label, primary)).chain(row.value.iter().map(move |value| (value, value_color)))
        }));
    for (line, color) in texts {
        items.extend(paint.text(line, color, Opacity::OPAQUE));
    }

    for (row, visual) in layout.rows.iter().zip(visuals) {
        items.extend(accessory_items(&row.accessory, visual, tokens, &paint));
    }
    Ok(items)
}

/// Карточка группы: поверхность с ободком, как у остальных панелей камеры (решение 297).
fn card_item(card: Rect, tokens: &UiKitTokens, scale: PxPerPt) -> Result<DrawItem, ListError> {
    let center = card.center();
    let placement = NodePlacementPx {
        size: PxSize::new(scale.px(card.size.width), scale.px(card.size.height)),
        transform: Affine2::translate(scale.px(center.x), scale.px(center.y)),
        opacity: 1.0,
    };
    let site = MemberSite {
        shape: GlassShape::RoundedRect {
            corner_radius_pt: tokens.list.group_corner_radius_pt as f32,
        },
        placement: &placement,
        press: PressState::RELEASED,
    };
    let (item, _host) =
        surface_member(tokens, SurfaceRole::EdgedPanel, site, scale, 1.0, Opacity::OPAQUE).map_err(ListError::from)?;
    Ok(DrawItem::Shape(item))
}

fn accessory_items(
    accessory: &AccessoryLayout,
    visual: &RowVisual,
    tokens: &UiKitTokens,
    paint: &PagePainter,
) -> Vec<DrawItem> {
    let list = &tokens.list;
    match accessory {
        AccessoryLayout::None => Vec::new(),
        AccessoryLayout::Chevron { frame } => {
            vec![paint.icon(IconId::ChevronRight, *frame, list.chevron_color, Opacity::OPAQUE)]
        }
        AccessoryLayout::Check { frame, state } => match state {
            CheckState::Checked => {
                vec![paint.icon(IconId::Check, *frame, tokens.colors.focus_yellow, Opacity::OPAQUE)]
            }
            CheckState::Unchecked => Vec::new(),
        },
        AccessoryLayout::Switch { track, .. } => {
            let progress = visual.knob_progress.clamp(0.0, 1.0);
            // Дорожка плавно перекрашивается из «выкл» в акцент вместе с ходом ползунка.
            let track_color = list.switch_track_off.lerp(tokens.colors.focus_yellow, progress);
            let diameter = list.switch_knob_diameter_pt();
            let travel = track.size.width - 2.0 * list.switch_knob_inset_pt - diameter;
            let knob_left = track.origin.x + list.switch_knob_inset_pt + travel * f64::from(progress);
            let knob = Rect::from_xywh(
                knob_left,
                track.origin.y + list.switch_knob_inset_pt,
                diameter,
                diameter,
            );
            vec![paint.capsule(*track, track_color), paint.circle(knob, list.switch_knob)]
        }
        AccessoryLayout::Slider { track, state, .. } => {
            let fraction = f64::from(state.fraction().clamp(0.0, 1.0));
            let knob_diameter = list.slider_knob_diameter_pt;
            let knob_center_x = track.min_x() + track.size.width * fraction;
            let knob_center_y = track.center().y;
            let active_width = (knob_center_x - track.min_x()).max(track.size.height);
            let active_track = Rect::from_xywh(track.min_x(), track.min_y(), active_width, track.size.height);
            let knob_rect = Rect::from_xywh(
                knob_center_x - knob_diameter * 0.5,
                knob_center_y - knob_diameter * 0.5,
                knob_diameter,
                knob_diameter,
            );
            vec![
                paint.capsule(*track, list.slider_track_bg),
                paint.capsule(active_track, tokens.colors.focus_yellow),
                paint.circle(knob_rect, list.slider_knob),
            ]
        }
    }
}
