//! Токены шапки страницы: кнопка «назад» слева и заголовок по центру.
//!
//! `[doc]` — Apple HIG (панель навигации 44 pt, цель касания не меньше 44 pt); `[estimate]` — подгонка
//! по эскизам сессии 16 (вариант F-A), не Apple.

use serde::{Deserialize, Serialize};

use super::error::TokenError;

/// Размеры шапки. Единицы — pt страницы.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NavigationTokens {
    /// Высота панели под строкой состояния. `[doc]` HIG: 44 pt.
    pub bar_height_pt: f64,
    /// Минимальная сторона области касания «назад». `[doc]` HIG: 44 pt.
    pub back_min_hit_pt: f64,
    /// Отступ квадрата иконки «‹» от левого края страницы. `[estimate]` 8 pt.
    pub back_leading_inset_pt: f64,
    /// Сторона квадрата иконки «‹». `[estimate]` 20 pt.
    pub back_icon_size_pt: f64,
    /// Зазор между иконкой и подписью «назад». `[estimate]` 2 pt.
    pub back_icon_gap_pt: f64,
    /// Запас справа от подписи внутри области касания. `[estimate]` 8 pt.
    pub back_trailing_inset_pt: f64,
    /// Доля ширины страницы, больше которой подпись «назад» не растёт (дальше сокращается). `[estimate]` 0,4.
    pub back_label_max_share: f64,
    /// Минимальный зазор между областью «назад» и заголовком. `[estimate]` 8 pt.
    pub title_gap_pt: f64,
    /// Непрозрачность нажатой кнопки «назад». `[estimate]` 0,4 (iOS гасит подпись при нажатии).
    pub back_pressed_opacity: f32,
}

impl Default for NavigationTokens {
    fn default() -> Self {
        Self {
            bar_height_pt: 44.0,
            back_min_hit_pt: 44.0,
            back_leading_inset_pt: 8.0,
            back_icon_size_pt: 20.0,
            back_icon_gap_pt: 2.0,
            back_trailing_inset_pt: 8.0,
            back_label_max_share: 0.4,
            title_gap_pt: 8.0,
            back_pressed_opacity: 0.4,
        }
    }
}

impl NavigationTokens {
    /// Проверка: размеры конечны и > 0, отступы >= 0, доля в (0, 1), непрозрачность в (0, 1], а высота панели
    /// не меньше минимальной цели касания (иначе область «назад» вылезла бы за панель).
    pub fn validate(&self) -> Result<(), TokenError> {
        let positive = [
            ("navigation.bar_height_pt", self.bar_height_pt),
            ("navigation.back_min_hit_pt", self.back_min_hit_pt),
            ("navigation.back_icon_size_pt", self.back_icon_size_pt),
        ];
        for (name, value) in positive {
            if !value.is_finite() || value <= 0.0 {
                return Err(TokenError::NonPositiveSize { name, value });
            }
        }
        let non_negative = [
            ("navigation.back_leading_inset_pt", self.back_leading_inset_pt),
            ("navigation.back_icon_gap_pt", self.back_icon_gap_pt),
            ("navigation.back_trailing_inset_pt", self.back_trailing_inset_pt),
            ("navigation.title_gap_pt", self.title_gap_pt),
        ];
        for (name, value) in non_negative {
            if !value.is_finite() || value < 0.0 {
                return Err(TokenError::OutOfRange { name, value });
            }
        }
        if !self.back_label_max_share.is_finite()
            || self.back_label_max_share <= 0.0
            || self.back_label_max_share >= 1.0
        {
            return Err(TokenError::OutOfRange {
                name: "navigation.back_label_max_share",
                value: self.back_label_max_share,
            });
        }
        if !self.back_pressed_opacity.is_finite() || self.back_pressed_opacity <= 0.0 || self.back_pressed_opacity > 1.0
        {
            return Err(TokenError::OutOfRange {
                name: "navigation.back_pressed_opacity",
                value: f64::from(self.back_pressed_opacity),
            });
        }
        if self.bar_height_pt < self.back_min_hit_pt {
            return Err(TokenError::OutOfRange {
                name: "navigation.bar_height_pt",
                value: self.bar_height_pt,
            });
        }
        Ok(())
    }
}
