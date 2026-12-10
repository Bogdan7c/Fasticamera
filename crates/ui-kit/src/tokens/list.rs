//! Токены сгруппированного списка (строки, карточки групп, переключатель-«пилюля»).
//!
//! Образец — «Настройки» iOS: карточка группы со скруглёнными углами, строки «название — значение ›»,
//! тонкие разделители с отступом слева, подпись группы сверху и пояснение снизу (решение 355).
//! `ui-kit` не знает, что это «настройки»: токены описывают только вид списка.
//!
//! # Происхождение чисел
//! * `[doc]` — Apple HIG: минимальная цель касания 44 pt, переключатель 51 × 31 pt, поля 16 pt, волосяная
//!   линия 0,5 pt;
//! * `[estimate]` — подгонка, не Apple: остальное (по эскизам сессии 16, вариант F-A).
//!
//! Цвет «включено» у переключателя и цвет галочки сюда не входят: это акцент `ColorTokens::focus_yellow`
//! (решение 355), его берёт вид.

use serde::{Deserialize, Serialize};
use ui_draw::color::DisplayColor;

use super::error::TokenError;

/// Размеры и цвета списка. Единицы — pt страницы (1 pt = ширина экрана / 440 px, решение 82).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ListTokens {
    /// Высота строки. `[doc]` HIG: минимальная цель касания 44 pt.
    pub row_height_pt: f64,
    /// Радиус скругления карточки группы. `[estimate]` подгонка по эскизам: 12 pt (в iOS ≈ 10–26 по версии).
    pub group_corner_radius_pt: f64,
    /// Поле страницы слева и справа от карточки. `[doc]` iOS: 16 pt.
    pub side_margin_pt: f64,
    /// Отступ содержимого строки от края карточки (название слева, значение справа). `[doc]` iOS: 16 pt.
    pub row_content_inset_pt: f64,
    /// Отступ разделителя от левого края карточки; справа разделитель доходит до края. `[doc]` iOS: 16 pt.
    pub separator_inset_pt: f64,
    /// Толщина разделителя. `[doc]` волосяная линия 0,5 pt.
    pub separator_thickness_pt: f64,
    /// Цвет разделителя. `[estimate]` белый, альфа 0,13.
    pub separator_color: DisplayColor,
    /// Высота строки подписи группы (над карточкой). `[estimate]` 18 pt под кегль 13 pt.
    pub caption_line_height_pt: f64,
    /// Зазор между подписью и карточкой. `[estimate]` 6 pt.
    pub caption_gap_pt: f64,
    /// Отступ подписи и пояснения от края карточки. `[doc]` iOS: 16 pt (как у содержимого строки).
    pub caption_inset_pt: f64,
    /// Высота строки пояснения (под карточкой). `[estimate]` 17 pt под кегль 13 pt.
    pub footnote_line_height_pt: f64,
    /// Зазор между карточкой и пояснением. `[estimate]` 8 pt.
    pub footnote_gap_pt: f64,
    /// Промежуток между группами (от низа группы до подписи следующей). `[estimate]` 24 pt.
    pub group_spacing_pt: f64,
    /// Минимальный зазор между названием и значением в строке. `[estimate]` 12 pt.
    pub value_gap_pt: f64,
    /// Доля ширины строки, которую значение занимает до того, как название начнёт сокращаться
    /// (правило приоритета, см. `text_fit`). `[estimate]` 0,6.
    pub value_max_share: f64,
    /// Сторона квадрата иконки «›». `[estimate]` 18 pt.
    pub chevron_size_pt: f64,
    /// Расстояние от правого края карточки до правого края квадрата «›». `[derived]` поле иконки Phosphor
    /// ≈ 29 % стороны (≈ 5 pt при 18 pt), поэтому 11 pt + 5 pt поля = 16 pt видимого отступа.
    pub chevron_trailing_inset_pt: f64,
    /// Зазор между значением и «›». `[estimate]` 4 pt.
    pub chevron_gap_pt: f64,
    /// Цвет «›». `[estimate]` белый, альфа 0,35.
    pub chevron_color: DisplayColor,
    /// Сторона квадрата иконки-галочки. `[estimate]` 20 pt.
    pub check_size_pt: f64,
    /// Расстояние от правого края карточки до правого края квадрата галочки. `[derived]` как у «›»
    /// (поле иконки ≈ 29 % стороны: 20 pt даёт ≈ 6 pt), 10 pt + 6 pt = 16 pt.
    pub check_trailing_inset_pt: f64,
    /// Ширина переключателя. `[doc]` iOS: 51 pt.
    pub switch_width_pt: f64,
    /// Высота переключателя. `[doc]` iOS: 31 pt.
    pub switch_height_pt: f64,
    /// Зазор между краем дорожки и ползунком. `[doc]` iOS: 2 pt (ползунок 27 pt).
    pub switch_knob_inset_pt: f64,
    /// Цвет дорожки выключенного переключателя. `[estimate]` белый, альфа 0,2 (на тёмной карточке — тёмно-серый).
    pub switch_track_off: DisplayColor,
    /// Цвет ползунка. `[doc]` iOS: белый.
    pub switch_knob: DisplayColor,
    /// Подсветка нажатой строки. `[estimate]` белый, альфа 0,12.
    pub pressed_highlight: DisplayColor,
    /// Высота строки со встроенным ползунком (`[estimate]` верхняя полоса подпись+значение + нижняя дорожка).
    pub slider_row_height_pt: f64,
    /// Толщина дорожки встроенного ползунка. `[estimate]` 4 pt.
    pub slider_track_height_pt: f64,
    /// Диаметр ручки встроенного ползунка. `[estimate]` 24 pt.
    pub slider_knob_diameter_pt: f64,
    /// Цвет фоновой части дорожки ползунка. `[estimate]` белый, альфа 0,22.
    pub slider_track_bg: DisplayColor,
    /// Цвет ручки ползунка. `[doc]` iOS: белый.
    pub slider_knob: DisplayColor,
    /// Подложка интерактивной плашки значения справа (нажатие открывает цифровую клавиатуру).
    pub slider_value_pill_bg: DisplayColor,
    /// Скругление плашки значения ползунка. `[estimate]` 6 pt.
    pub slider_value_pill_corner_radius_pt: f64,
    /// Горизонтальный внутренний отступ плашки значения ползунка. `[estimate]` 8 pt.
    pub slider_value_pill_padding_x_pt: f64,
    /// Высота плашки значения ползунка. `[estimate]` 26 pt.
    pub slider_value_pill_height_pt: f64,
    /// Высота полосы касания вокруг дорожки ползунка: только тап или начало перетаскивания внутри неё меняют
    /// значение (тап по названию строки — нет). `[doc]` Apple HIG: минимальная цель касания 44 pt.
    pub slider_track_hit_height_pt: f64,
}

impl Default for ListTokens {
    fn default() -> Self {
        Self {
            row_height_pt: 44.0,
            group_corner_radius_pt: 12.0,
            side_margin_pt: 16.0,
            row_content_inset_pt: 16.0,
            separator_inset_pt: 16.0,
            separator_thickness_pt: 0.5,
            separator_color: DisplayColor::WHITE.with_alpha(0.13),
            caption_line_height_pt: 18.0,
            caption_gap_pt: 6.0,
            caption_inset_pt: 16.0,
            footnote_line_height_pt: 17.0,
            footnote_gap_pt: 8.0,
            group_spacing_pt: 24.0,
            value_gap_pt: 12.0,
            value_max_share: 0.6,
            chevron_size_pt: 18.0,
            chevron_trailing_inset_pt: 11.0,
            chevron_gap_pt: 4.0,
            chevron_color: DisplayColor::WHITE.with_alpha(0.35),
            check_size_pt: 20.0,
            check_trailing_inset_pt: 10.0,
            switch_width_pt: 51.0,
            switch_height_pt: 31.0,
            switch_knob_inset_pt: 2.0,
            switch_track_off: DisplayColor::WHITE.with_alpha(0.2),
            switch_knob: DisplayColor::WHITE,
            pressed_highlight: DisplayColor::WHITE.with_alpha(0.12),
            slider_row_height_pt: 76.0,
            slider_track_height_pt: 4.0,
            slider_knob_diameter_pt: 24.0,
            slider_track_bg: DisplayColor::WHITE.with_alpha(0.22),
            slider_knob: DisplayColor::WHITE,
            slider_value_pill_bg: DisplayColor::WHITE.with_alpha(0.12),
            slider_value_pill_corner_radius_pt: 6.0,
            slider_value_pill_padding_x_pt: 8.0,
            slider_value_pill_height_pt: 26.0,
            slider_track_hit_height_pt: 44.0,
        }
    }
}

impl ListTokens {
    /// Диаметр ползунка: высота дорожки минус зазоры сверху и снизу.
    pub fn switch_knob_diameter_pt(&self) -> f64 {
        self.switch_height_pt - 2.0 * self.switch_knob_inset_pt
    }

    /// Проверка: размеры конечны и > 0, отступы и зазоры конечны и >= 0, доля в (0, 1), цвета в 0..1,
    /// ползунок помещается в дорожку и дорожка шире высоты (иначе это не «пилюля»).
    pub fn validate(&self) -> Result<(), TokenError> {
        let positive = [
            ("list.row_height_pt", self.row_height_pt),
            ("list.separator_thickness_pt", self.separator_thickness_pt),
            ("list.caption_line_height_pt", self.caption_line_height_pt),
            ("list.footnote_line_height_pt", self.footnote_line_height_pt),
            ("list.chevron_size_pt", self.chevron_size_pt),
            ("list.check_size_pt", self.check_size_pt),
            ("list.switch_width_pt", self.switch_width_pt),
            ("list.switch_height_pt", self.switch_height_pt),
            ("list.slider_row_height_pt", self.slider_row_height_pt),
            ("list.slider_track_height_pt", self.slider_track_height_pt),
            ("list.slider_knob_diameter_pt", self.slider_knob_diameter_pt),
            ("list.slider_value_pill_height_pt", self.slider_value_pill_height_pt),
            ("list.slider_track_hit_height_pt", self.slider_track_hit_height_pt),
        ];
        for (name, value) in positive {
            if !value.is_finite() || value <= 0.0 {
                return Err(TokenError::NonPositiveSize { name, value });
            }
        }
        let non_negative = [
            ("list.group_corner_radius_pt", self.group_corner_radius_pt),
            ("list.side_margin_pt", self.side_margin_pt),
            ("list.row_content_inset_pt", self.row_content_inset_pt),
            ("list.separator_inset_pt", self.separator_inset_pt),
            ("list.caption_gap_pt", self.caption_gap_pt),
            ("list.caption_inset_pt", self.caption_inset_pt),
            ("list.footnote_gap_pt", self.footnote_gap_pt),
            ("list.group_spacing_pt", self.group_spacing_pt),
            ("list.value_gap_pt", self.value_gap_pt),
            ("list.chevron_trailing_inset_pt", self.chevron_trailing_inset_pt),
            ("list.chevron_gap_pt", self.chevron_gap_pt),
            ("list.check_trailing_inset_pt", self.check_trailing_inset_pt),
            ("list.switch_knob_inset_pt", self.switch_knob_inset_pt),
            (
                "list.slider_value_pill_corner_radius_pt",
                self.slider_value_pill_corner_radius_pt,
            ),
            (
                "list.slider_value_pill_padding_x_pt",
                self.slider_value_pill_padding_x_pt,
            ),
        ];
        for (name, value) in non_negative {
            if !value.is_finite() || value < 0.0 {
                return Err(TokenError::OutOfRange { name, value });
            }
        }
        if !self.value_max_share.is_finite() || self.value_max_share <= 0.0 || self.value_max_share >= 1.0 {
            return Err(TokenError::OutOfRange {
                name: "list.value_max_share",
                value: self.value_max_share,
            });
        }
        if self.switch_knob_diameter_pt() <= 0.0 {
            return Err(TokenError::OutOfRange {
                name: "list.switch_knob_inset_pt",
                value: self.switch_knob_inset_pt,
            });
        }
        if self.switch_width_pt <= self.switch_height_pt {
            return Err(TokenError::OutOfRange {
                name: "list.switch_width_pt",
                value: self.switch_width_pt,
            });
        }
        let colors = [
            ("list.separator_color", self.separator_color),
            ("list.chevron_color", self.chevron_color),
            ("list.switch_track_off", self.switch_track_off),
            ("list.switch_knob", self.switch_knob),
            ("list.pressed_highlight", self.pressed_highlight),
            ("list.slider_track_bg", self.slider_track_bg),
            ("list.slider_knob", self.slider_knob),
            ("list.slider_value_pill_bg", self.slider_value_pill_bg),
        ];
        for (name, color) in colors {
            if !color.is_valid() {
                return Err(TokenError::InvalidColor { name });
            }
        }
        Ok(())
    }
}
