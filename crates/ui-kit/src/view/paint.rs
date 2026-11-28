//! Примитивы рисования страницы: прямоугольник, капсула, круг, подпись, иконка — из pt страницы в px.
//!
//! Общие для видов списка и шапки. Координаты страницы (pt, начало слева-сверху, `y` вниз) переводятся
//! в пиксели умножением на масштаб; поворота нет — страницы настроек остаются портретными (решение 357).

use ui_core::geometry::Rect;
use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::{DrawItem, IconItem, ShapeItem, TextItem};
use ui_draw::geometry::{PxPoint, PxRect, PxSize};
use ui_draw::icons::IconId;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;

use super::scale::PxPerPt;
use crate::list::PlacedLine;

/// Перевод pt страницы в пиксели.
#[derive(Debug, Clone, Copy)]
pub(super) struct PagePainter {
    pub scale: PxPerPt,
}

impl PagePainter {
    fn center_transform(&self, rect: Rect) -> Affine2 {
        let center = rect.center();
        Affine2::translate(self.scale.px(center.x), self.scale.px(center.y))
    }

    pub fn size_px(&self, rect: Rect) -> PxSize {
        PxSize::new(self.scale.px(rect.size.width), self.scale.px(rect.size.height))
    }

    /// Прямоугольник страницы в пикселях (для обрезки).
    pub fn rect_px(&self, rect: Rect) -> PxRect {
        PxRect::new(
            PxPoint::new(self.scale.px(rect.origin.x), self.scale.px(rect.origin.y)),
            self.size_px(rect),
        )
    }

    fn fill(&self, geometry: ShapeGeometry, transform: Affine2, fill: DisplayColor) -> DrawItem {
        DrawItem::Shape(ShapeItem {
            geometry,
            transform,
            fill,
            stroke: None,
            shadow: None,
            opacity: Opacity::OPAQUE,
        })
    }

    /// Прямоугольник с острыми углами.
    pub fn rect(&self, rect: Rect, fill: DisplayColor) -> DrawItem {
        let geometry = ShapeGeometry::RoundedRect {
            size: self.size_px(rect),
            corner: CornerSpec::continuous(0.0),
        };
        self.fill(geometry, self.center_transform(rect), fill)
    }

    /// Скруглённый прямоугольник (форма карточки при подсветке строки).
    pub fn rounded_rect(&self, rect: Rect, corner_radius_pt: f64, fill: DisplayColor) -> DrawItem {
        let geometry = ShapeGeometry::RoundedRect {
            size: self.size_px(rect),
            corner: CornerSpec::continuous(self.scale.px(corner_radius_pt)),
        };
        self.fill(geometry, self.center_transform(rect), fill)
    }

    pub fn capsule(&self, rect: Rect, fill: DisplayColor) -> DrawItem {
        let geometry = ShapeGeometry::Capsule {
            size: self.size_px(rect),
        };
        self.fill(geometry, self.center_transform(rect), fill)
    }

    /// Круг с центром в `rect` (диаметр — меньшая сторона).
    pub fn circle(&self, rect: Rect, fill: DisplayColor) -> DrawItem {
        let size = self.size_px(rect);
        let geometry = ShapeGeometry::Circle {
            diameter: size.width.min(size.height),
        };
        self.fill(geometry, self.center_transform(rect), fill)
    }

    /// Строка текста по левому краю и вертикальному центру (по высоте заглавных). Пустая строка — `None`.
    pub fn text(&self, placed: &PlacedLine, color: DisplayColor, opacity: Opacity) -> Option<DrawItem> {
        if placed.line.run.glyphs.is_empty() {
            return None;
        }
        let baseline = self.scale.px(placed.center_y_pt) + placed.line.run.cap_height_px * 0.5;
        Some(DrawItem::Text(TextItem {
            run: placed.line.run.clone(),
            transform: Affine2::translate(self.scale.px(placed.left_pt), baseline),
            color,
            opacity,
        }))
    }

    /// Иконка в квадрате `frame`.
    pub fn icon(&self, icon: IconId, frame: Rect, color: DisplayColor, opacity: Opacity) -> DrawItem {
        DrawItem::Icon(IconItem {
            icon,
            transform: self.center_transform(frame),
            size_px: self.size_px(frame),
            color,
            opacity,
        })
    }
}
