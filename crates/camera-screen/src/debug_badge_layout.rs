//! Раскладка значка «Debug» на экране камеры (план `flight-recorder`, решение FR18).
//!
//! Значок — небольшая жёлтая пилюля по центру верхней служебной зоны: сразу под полосой системы (внутри безопасной
//! зоны), выше ряда значков и верхней панели видео. Видна, пока журнал «чёрного ящика» включён: забытый журнал
//! стоит скорости (E18) и исказит впечатление от камеры. Цвета и шрифт — токены `ui-kit`, числа — здесь.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Ошибка раскладки значка «Debug».
#[derive(Debug, Clone, PartialEq, Error)]
pub enum DebugBadgeLayoutError {
    /// Число должно быть конечным и > 0.
    #[error("значение раскладки значка Debug {field} должно быть конечным и > 0, получено {value}")]
    NotPositive { field: &'static str, value: f64 },
    /// Число должно быть конечным и >= 0.
    #[error("значение раскладки значка Debug {field} должно быть конечным и >= 0, получено {value}")]
    Negative { field: &'static str, value: f64 },
    /// Подпись пуста: значок без слова был бы непонятной жёлтой точкой.
    #[error("подпись значка Debug пуста")]
    EmptyText,
}

/// Раскладка и подпись значка «Debug».
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DebugBadgeLayout {
    /// Подпись значка (английская, слово владельца: не «LOG», «чтобы не было путаницы»).
    pub text: String,
    /// Отступ верха пилюли от нижнего края верхней безопасной зоны, pt. `[estimate]` 6.
    pub top_margin_pt: f64,
    /// Высота пилюли, pt. `[estimate]` 22: заметно, но ниже плашки LOCK (30) и не лезет в кадр.
    pub height_pt: f64,
    /// Поле слева и справа от подписи, pt. `[estimate]` 10.
    pub horizontal_padding_pt: f64,
}

impl Default for DebugBadgeLayout {
    fn default() -> Self {
        Self {
            text: "Debug".to_owned(),
            top_margin_pt: 6.0,
            height_pt: 22.0,
            horizontal_padding_pt: 10.0,
        }
    }
}

impl DebugBadgeLayout {
    /// Проверка значений: подпись не пуста, размеры конечны.
    pub fn validate(&self) -> Result<(), DebugBadgeLayoutError> {
        if self.text.trim().is_empty() {
            return Err(DebugBadgeLayoutError::EmptyText);
        }
        for (field, value) in [
            ("debug_badge.height_pt", self.height_pt),
            ("debug_badge.horizontal_padding_pt", self.horizontal_padding_pt),
        ] {
            if !(value.is_finite() && value > 0.0) {
                return Err(DebugBadgeLayoutError::NotPositive { field, value });
            }
        }
        if !(self.top_margin_pt.is_finite() && self.top_margin_pt >= 0.0) {
            return Err(DebugBadgeLayoutError::Negative {
                field: "debug_badge.top_margin_pt",
                value: self.top_margin_pt,
            });
        }
        Ok(())
    }
}
