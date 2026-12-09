//! Геометрия капли выдержки и карточки «Выдержка + ISO» (сессия 08e, расширение видеопресетами 10).

use ui_core::geometry::{Point, Rect, Size};

use super::geometry::ScreenGeometry;
use crate::white_config::WhiteButtonSide;

/// Вариант высоты и раскладки карточки «Выдержка + ISO».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManualExposureCardVariant {
    /// Обычная раскладка `PHOTO` / `CALIBRATE` (без ряда чипов).
    Photo,
    /// Раскладка режима `VIDEO` с рядом из 4 чипов выдержки сверху (`+44 pt`).
    VideoWithPresets,
}

impl ScreenGeometry {
    /// Рамка капли выдержки в ряду затвора: всегда строго с противоположной стороны от кнопки белого.
    pub(crate) fn manual_exposure_button(&self, white_side: WhiteButtonSide) -> Rect {
        self.white_button(white_side.opposite())
    }

    fn manual_presets_extra_pt(&self, variant: ManualExposureCardVariant) -> f64 {
        match variant {
            ManualExposureCardVariant::Photo => 0.0,
            ManualExposureCardVariant::VideoWithPresets => self.config().video.manual_presets_extra_height_pt,
        }
    }

    /// Рамка карточки «Выдержка + ISO» в `PHOTO`.
    pub(crate) fn manual_exposure_card(&self) -> Rect {
        self.manual_exposure_card_for(ManualExposureCardVariant::Photo)
    }

    /// Рамка карточки «Выдержка + ISO» для заданного варианта.
    pub(crate) fn manual_exposure_card_for(&self, variant: ManualExposureCardVariant) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let height = layout.card_height_pt(card) + self.manual_presets_extra_pt(variant);
        self.bottom_anchored(card.width_pt, height, card.bottom_inset_pt)
    }

    /// Точка внутри карточки «Выдержка + ISO»: x — от середины, y — от верха карточки.
    fn manual_exposure_point_for(
        &self,
        variant: ManualExposureCardVariant,
        offset_from_center_x_pt: f64,
        center_from_top_pt: f64,
    ) -> Point {
        let rect = self.manual_exposure_card_for(variant);
        Point::new(
            rect.center().x + offset_from_center_x_pt,
            rect.min_y() + center_from_top_pt,
        )
    }

    /// Кнопка «×» карточки выдержки и ISO.
    pub(crate) fn manual_exposure_close_button(&self) -> Rect {
        self.manual_exposure_close_button_for(ManualExposureCardVariant::Photo)
    }

    pub(crate) fn manual_exposure_close_button_for(&self, variant: ManualExposureCardVariant) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let diameter = card.button_diameter_pt;
        let center = self.manual_exposure_point_for(
            variant,
            card.left_button.offset_from_center_x_pt,
            layout.close_center_from_top_pt(),
        );
        Rect::centered_at(center, Size::new(diameter, diameter))
    }

    pub(crate) fn manual_exposure_shutter_header_center_for(&self, variant: ManualExposureCardVariant) -> Point {
        let layout = &self.config().manual_exposure_card;
        self.manual_exposure_point_for(variant, 0.0, layout.shutter_header_center_from_top_pt)
    }

    /// Зона касания чипа `index` (`0..4`) быстрого пресета выдержки в `VIDEO`.
    pub(crate) fn manual_exposure_shutter_preset_chip(&self, variant: ManualExposureCardVariant, index: usize) -> Rect {
        let card_rect = self.manual_exposure_card_for(variant);
        self.config().video.manual_preset_chip_rect(card_rect, index)
    }

    /// Центр строки шапки ISO (`ISO  400`).
    pub(crate) fn manual_exposure_iso_header_center_for(&self, variant: ManualExposureCardVariant) -> Point {
        let layout = &self.config().manual_exposure_card;
        let extra = self.manual_presets_extra_pt(variant);
        self.manual_exposure_point_for(variant, 0.0, layout.iso_header_center_from_top_pt + extra)
    }

    /// Центр индикатора режима (`AUTO / S / ISO / M`) справа сверху (симметрично «×»).
    pub(crate) fn manual_exposure_mode_badge_center_for(&self, variant: ManualExposureCardVariant) -> Point {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        self.manual_exposure_point_for(
            variant,
            card.right_button.offset_from_center_x_pt,
            layout.shutter_header_center_from_top_pt,
        )
    }

    /// Зона касания кнопки `Auto` для выдержки (слева от линейки выдержки).
    pub(crate) fn manual_exposure_shutter_auto_touch(&self) -> Rect {
        self.manual_exposure_shutter_auto_touch_for(ManualExposureCardVariant::Photo)
    }

    pub(crate) fn manual_exposure_shutter_auto_touch_for(&self, variant: ManualExposureCardVariant) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let extra = self.manual_presets_extra_pt(variant);
        let center = self.manual_exposure_point_for(
            variant,
            card.left_button.offset_from_center_x_pt,
            layout.shutter_ruler_center_from_top_pt + extra,
        );
        Rect::centered_at(
            center,
            Size::new(layout.auto_button_touch_width_pt, layout.ruler_touch_height_pt),
        )
    }

    /// Зона касания кнопки `Auto` для ISO (слева от линейки ISO).
    pub(crate) fn manual_exposure_iso_auto_touch(&self) -> Rect {
        self.manual_exposure_iso_auto_touch_for(ManualExposureCardVariant::Photo)
    }

    pub(crate) fn manual_exposure_iso_auto_touch_for(&self, variant: ManualExposureCardVariant) -> Rect {
        let card = &self.config().card;
        let layout = &self.config().manual_exposure_card;
        let extra = self.manual_presets_extra_pt(variant);
        let center = self.manual_exposure_point_for(
            variant,
            card.left_button.offset_from_center_x_pt,
            layout.iso_ruler_center_from_top_pt + extra,
        );
        Rect::centered_at(
            center,
            Size::new(layout.auto_button_touch_width_pt, layout.ruler_touch_height_pt),
        )
    }

    /// Зона логарифмической шкалы выдержки.
    pub(crate) fn manual_exposure_shutter_ruler(&self) -> Rect {
        self.manual_exposure_shutter_ruler_for(ManualExposureCardVariant::Photo)
    }

    pub(crate) fn manual_exposure_shutter_ruler_for(&self, variant: ManualExposureCardVariant) -> Rect {
        let layout = &self.config().manual_exposure_card;
        let extra = self.manual_presets_extra_pt(variant);
        let center = self.manual_exposure_point_for(variant, 0.0, layout.shutter_ruler_center_from_top_pt + extra);
        Rect::centered_at(center, Size::new(layout.ruler_width_pt, layout.ruler_touch_height_pt))
    }

    /// Зона логарифмической шкалы ISO.
    pub(crate) fn manual_exposure_iso_ruler(&self) -> Rect {
        self.manual_exposure_iso_ruler_for(ManualExposureCardVariant::Photo)
    }

    pub(crate) fn manual_exposure_iso_ruler_for(&self, variant: ManualExposureCardVariant) -> Rect {
        let layout = &self.config().manual_exposure_card;
        let extra = self.manual_presets_extra_pt(variant);
        let center = self.manual_exposure_point_for(variant, 0.0, layout.iso_ruler_center_from_top_pt + extra);
        Rect::centered_at(center, Size::new(layout.ruler_width_pt, layout.ruler_touch_height_pt))
    }
}
