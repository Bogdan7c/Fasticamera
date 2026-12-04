//! Геометрия капли выдержки и карточки «Выдержка + ISO» (сессия 08e).

use ui_core::geometry::{Point, Rect, Size};

use super::geometry::ScreenGeometry;
use crate::white_config::WhiteButtonSide;

impl ScreenGeometry {
    /// Рамка капли выдержки в ряду затвора: всегда строго с противоположной стороны от кнопки белого.
    pub(crate) fn manual_exposure_button(&self, white_side: WhiteButtonSide) -> Rect {
        self.white_button(white_side.opposite())
    }

    /// Рамка карточки «Выдержка + ISO»: ширина, радиус и низ как у обычной, высота на `extra_height_pt` больше.
    pub(crate) fn manual_exposure_card(&self) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        self.bottom_anchored(card.width_pt, layout.card_height_pt(card), card.bottom_inset_pt)
    }

    /// Точка внутри карточки «Выдержка + ISO»: x — от середины, y — от верха карточки.
    fn manual_exposure_point(&self, offset_from_center_x_pt: f64, center_from_top_pt: f64) -> Point {
        let rect = self.manual_exposure_card();
        Point::new(
            rect.center().x + offset_from_center_x_pt,
            rect.min_y() + center_from_top_pt,
        )
    }

    /// Кнопка «×» карточки выдержки и ISO (выровнена по левой кнопке карточки и центру шапки выдержки).
    pub(crate) fn manual_exposure_close_button(&self) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let diameter = card.button_diameter_pt;
        let center = self.manual_exposure_point(
            card.left_button.offset_from_center_x_pt,
            layout.close_center_from_top_pt(),
        );
        Rect::centered_at(center, Size::new(diameter, diameter))
    }

    /// Центр строки шапки выдержки (`SHUTTER  1/20`).
    pub(crate) fn manual_exposure_shutter_header_center(&self) -> Point {
        let layout = &self.config().manual_exposure_card;
        self.manual_exposure_point(0.0, layout.shutter_header_center_from_top_pt)
    }

    /// Центр строки шапки ISO (`ISO  400`).
    pub(crate) fn manual_exposure_iso_header_center(&self) -> Point {
        let layout = &self.config().manual_exposure_card;
        self.manual_exposure_point(0.0, layout.iso_header_center_from_top_pt)
    }

    /// Центр индикатора режима (`AUTO / S / ISO / M`) справа сверху (симметрично «×»).
    pub(crate) fn manual_exposure_mode_badge_center(&self) -> Point {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        self.manual_exposure_point(
            card.right_button.offset_from_center_x_pt,
            layout.shutter_header_center_from_top_pt,
        )
    }

    /// Зона касания кнопки `Auto` для выдержки (слева от линейки выдержки, под «×»).
    pub(crate) fn manual_exposure_shutter_auto_touch(&self) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let center = self.manual_exposure_point(
            card.left_button.offset_from_center_x_pt,
            layout.shutter_ruler_center_from_top_pt,
        );
        Rect::centered_at(
            center,
            Size::new(layout.auto_button_touch_width_pt, layout.ruler_touch_height_pt),
        )
    }

    /// Зона касания кнопки `Auto` для ISO (слева от линейки ISO, в одной колонке с `Auto` выдержки).
    pub(crate) fn manual_exposure_iso_auto_touch(&self) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let center = self.manual_exposure_point(
            card.left_button.offset_from_center_x_pt,
            layout.iso_ruler_center_from_top_pt,
        );
        Rect::centered_at(
            center,
            Size::new(layout.auto_button_touch_width_pt, layout.ruler_touch_height_pt),
        )
    }

    /// Зона логарифмической шкалы выдержки.
    pub(crate) fn manual_exposure_shutter_ruler(&self) -> Rect {
        let layout = &self.config().manual_exposure_card;
        let center = self.manual_exposure_point(0.0, layout.shutter_ruler_center_from_top_pt);
        Rect::centered_at(center, Size::new(layout.ruler_width_pt, layout.ruler_touch_height_pt))
    }

    /// Зона логарифмической шкалы ISO.
    pub(crate) fn manual_exposure_iso_ruler(&self) -> Rect {
        let layout = &self.config().manual_exposure_card;
        let center = self.manual_exposure_point(0.0, layout.iso_ruler_center_from_top_pt);
        Rect::centered_at(center, Size::new(layout.ruler_width_pt, layout.ruler_touch_height_pt))
    }
}
