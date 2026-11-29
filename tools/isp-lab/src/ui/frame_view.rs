//! Область кадра (слева): рисует картинку движка пиксель в пиксель, шторку, подписи сторон и принимает мышь.
//!
//! Ввод (колесо, перетаскивание, наведение) переводится в физические пиксели области и отдаётся состоянию
//! ([`UiState`]): само решение «что это значит» принимает оно, а не рисование.

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, Event, FontId, MouseWheelSource, MouseWheelUnit, Painter, PointerButton,
    Pos2, Rect, Response, Sense, Stroke, Ui, vec2,
};

use crate::engine::api::EngineSnapshot;
use crate::view::{ComparisonLayout, Zoom};

use super::comparison_mode::ComparisonMode;
use super::frame_texture::FrameTexture;
use super::state::UiState;
use super::view_math::{DragTarget, WHEEL_NOTCHES_PER_PAGE, WHEEL_POINTS_PER_NOTCH, area_pixel, physical_extent};

/// Насколько близко к границе шторки нажатие её хватает, точки.
const SHUTTER_GRAB_RADIUS_POINTS: f32 = 10.0;
/// Фон области кадра за картинкой.
const AREA_BACKGROUND: Color32 = Color32::from_gray(16);
/// Отступ подписи сторон от угла, точки.
const LABEL_MARGIN: f32 = 8.0;
/// Размер шрифта подписей сторон.
const LABEL_FONT_SIZE: f32 = 15.0;

/// Рисует область кадра на всё доступное место и разбирает мышь.
pub(super) fn show(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot, texture: &FrameTexture) {
    let pixels_per_point = ui.ctx().pixels_per_point();
    let size = ui.available_size();
    let (response, painter) = ui.allocate_painter(size, Sense::click_and_drag());
    let area = response.rect;
    state.set_viewport(physical_extent(area.width(), area.height(), pixels_per_point));
    painter.rect_filled(area, CornerRadius::ZERO, AREA_BACKGROUND);

    if snapshot.series.is_none() {
        painter.text(
            area.center(),
            Align2::CENTER_CENTER,
            "серия не открыта",
            FontId::proportional(20.0),
            Color32::GRAY,
        );
        // Проба без серии бессмысленна, но курсор мог уйти: движку сообщим, что он вне кадра.
        state.set_probe(None);
        return;
    }
    draw_picture(&painter, area, pixels_per_point, texture);
    handle_pointer(ui, &response, state, pixels_per_point);
    draw_overlay(&painter, area, pixels_per_point, state);
}

/// Картинка: левый верхний угол области, размер картинки в точках — пиксели / `pixels_per_point`.
fn draw_picture(painter: &Painter, area: Rect, pixels_per_point: f32, texture: &FrameTexture) {
    if let Some(problem) = texture.problem() {
        painter.text(
            area.center(),
            Align2::CENTER_CENTER,
            problem,
            FontId::proportional(16.0),
            Color32::LIGHT_RED,
        );
        return;
    }
    let Some(texture_id) = texture.id() else {
        painter.text(
            area.center(),
            Align2::CENTER_CENTER,
            "ждём первый кадр…",
            FontId::proportional(18.0),
            Color32::GRAY,
        );
        return;
    };
    let [width, height] = texture.size_px();
    let size_points = vec2(width as f32, height as f32) / pixels_per_point;
    let target = Rect::from_min_size(area.min, size_points);
    let whole_texture = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    painter.image(texture_id, target, whole_texture, Color32::WHITE);
}

/// Мышь: наведение (проба), колесо (масштаб), перетаскивание (шторка или сдвиг).
fn handle_pointer(ui: &Ui, response: &Response, state: &mut UiState, pixels_per_point: f32) {
    let area = response.rect;
    let origin = [area.min.x, area.min.y];
    let extent = physical_extent(area.width(), area.height(), pixels_per_point);
    let hover_pixel = response
        .hover_pos()
        .and_then(|point| area_pixel([point.x, point.y], origin, pixels_per_point, extent));
    state.set_probe(hover_pixel);

    if response.hovered() {
        let notches = ui.input(|input| wheel_notches(&input.events));
        if notches != 0.0 {
            state.wheel_notches(notches, hover_pixel);
        }
    }

    if response.drag_started_by(PointerButton::Primary)
        && let Some(press) = ui.input(|input| input.pointer.press_origin())
    {
        state.begin_drag(
            (press.x - area.min.x) * pixels_per_point,
            SHUTTER_GRAB_RADIUS_POINTS * pixels_per_point,
        );
    }
    if response.dragged_by(PointerButton::Primary)
        && let Some(cursor) = response.interact_pointer_pos()
    {
        let delta = response.drag_delta() * pixels_per_point;
        state.drag_by([delta.x, delta.y], (cursor.x - area.min.x) * pixels_per_point);
    }
    if response.drag_stopped() {
        state.end_drag();
    }
    set_cursor_icon(ui, response, state, pixels_per_point);
}

/// Значок курсора: стрелки у границы шторки, «рука» при сдвиге увеличенного кадра.
fn set_cursor_icon(ui: &Ui, response: &Response, state: &UiState, pixels_per_point: f32) {
    let icon = match state.drag_target() {
        DragTarget::Shutter => Some(CursorIcon::ResizeHorizontal),
        DragTarget::Pan => Some(CursorIcon::Grabbing),
        DragTarget::None => {
            let near_shutter = response
                .hover_pos()
                .zip(state.placement().and_then(|placement| placement.shutter_x))
                .is_some_and(|(point, shutter_x)| {
                    let line_x = response.rect.min.x + shutter_x as f32 / pixels_per_point;
                    (point.x - line_x).abs() <= SHUTTER_GRAB_RADIUS_POINTS
                });
            if near_shutter {
                Some(CursorIcon::ResizeHorizontal)
            } else if response.hovered() && state.view.zoom != Zoom::Fit {
                Some(CursorIcon::Grab)
            } else {
                None
            }
        }
    };
    if let Some(icon) = icon {
        ui.ctx().set_cursor_icon(icon);
    }
}

/// Щелчки колеса за кадр: положительные — приблизить (колесо «от себя»).
fn wheel_notches(events: &[Event]) -> f32 {
    events
        .iter()
        .map(|event| match event {
            // Инерция тачпада после отрыва пальцев не должна дальше крутить масштаб.
            Event::MouseWheel {
                source: MouseWheelSource::Momentum,
                ..
            } => 0.0,
            Event::MouseWheel { unit, delta, .. } => match unit {
                MouseWheelUnit::Line => delta.y,
                MouseWheelUnit::Point => delta.y / WHEEL_POINTS_PER_NOTCH,
                MouseWheelUnit::Page => delta.y * WHEEL_NOTCHES_PER_PAGE,
            },
            _ => 0.0,
        })
        .sum()
}

/// Шторка и подписи сторон поверх картинки.
fn draw_overlay(painter: &Painter, area: Rect, pixels_per_point: f32, state: &UiState) {
    let labels = state.mode.side_labels();
    let left_corner = area.left_top() + vec2(LABEL_MARGIN, LABEL_MARGIN);
    let right_corner = area.right_top() + vec2(-LABEL_MARGIN, LABEL_MARGIN);
    match state.comparison().layout {
        ComparisonLayout::Single(_) => {
            // Показана одна сторона: её подпись — в левом углу.
            let shown = if state.mode == ComparisonMode::OnlySetA {
                labels.right
            } else {
                labels.left
            };
            draw_label(painter, left_corner, Align2::LEFT_TOP, shown);
        }
        ComparisonLayout::Shutter { .. } => {
            draw_label(painter, left_corner, Align2::LEFT_TOP, labels.left);
            draw_label(painter, right_corner, Align2::RIGHT_TOP, labels.right);
            if let Some(shutter_x) = state.placement().and_then(|placement| placement.shutter_x) {
                draw_shutter_line(painter, area, area.min.x + shutter_x as f32 / pixels_per_point);
            }
        }
        ComparisonLayout::SideBySide => {
            draw_label(painter, left_corner, Align2::LEFT_TOP, labels.left);
            let middle = area.center().x;
            painter.line_segment(
                [Pos2::new(middle, area.min.y), Pos2::new(middle, area.max.y)],
                Stroke::new(1.0, Color32::from_white_alpha(90)),
            );
            draw_label(
                painter,
                Pos2::new(middle + LABEL_MARGIN, area.min.y + LABEL_MARGIN),
                Align2::LEFT_TOP,
                labels.right,
            );
        }
    }
}

/// Вертикальная линия шторки с «ручкой» посередине (тёмная подложка — чтобы видно на любом кадре).
fn draw_shutter_line(painter: &Painter, area: Rect, line_x: f32) {
    let top = Pos2::new(line_x, area.min.y);
    let bottom = Pos2::new(line_x, area.max.y);
    painter.line_segment([top, bottom], Stroke::new(4.0, Color32::from_black_alpha(140)));
    painter.line_segment([top, bottom], Stroke::new(1.5, Color32::WHITE));
    let handle = Pos2::new(line_x, area.center().y);
    painter.circle_filled(handle, 9.0, Color32::from_black_alpha(170));
    painter.circle_stroke(handle, 9.0, Stroke::new(1.5, Color32::WHITE));
}

/// Подпись стороны на тёмной плашке.
fn draw_label(painter: &Painter, anchor: Pos2, align: Align2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(LABEL_FONT_SIZE), Color32::WHITE);
    let text_rect = align.anchor_size(anchor, galley.size());
    painter.rect_filled(
        text_rect.expand(4.0),
        CornerRadius::same(4),
        Color32::from_black_alpha(150),
    );
    painter.galley(text_rect.min, galley, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use egui::{Modifiers, TouchPhase, Vec2};

    use super::*;

    fn wheel(unit: MouseWheelUnit, y: f32) -> Event {
        wheel_from(unit, y, MouseWheelSource::Wheel)
    }

    fn wheel_from(unit: MouseWheelUnit, y: f32, source: MouseWheelSource) -> Event {
        Event::MouseWheel {
            unit,
            delta: Vec2::new(0.0, y),
            phase: TouchPhase::Move,
            source,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn wheel_units_become_notches_and_other_events_are_ignored() {
        let events = [
            wheel(MouseWheelUnit::Line, 1.0),
            wheel(MouseWheelUnit::Point, 25.0),
            wheel(MouseWheelUnit::Page, -1.0),
            Event::Zoom(2.0),
            wheel_from(MouseWheelUnit::Line, 5.0, MouseWheelSource::Momentum),
        ];
        // 1 + 0,5 − 3 = −1,5 щелчка; инерция тачпада не считается.
        assert_eq!(wheel_notches(&events), -1.5);
        assert_eq!(wheel_notches(&[]), 0.0);
    }
}
