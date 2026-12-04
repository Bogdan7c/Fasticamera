//! Раскладка всплывающей карточки «Выдержка + ISO» (сессия 08e).
//!
//! Карточка показывает две одновременные логарифмические шкалы (сверху «Выдержка», снизу «ISO»),
//! каждая с собственной кнопкой `Auto`, кнопкой закрытия «×» вверху слева и индикатором режима
//! (`AUTO / S / ISO / M`) над линейкой ISO.
//!
//! Вся интерактивная зона нижней линейки ISO лежит строго выше полосы системного жеста снизу (`53.8 pt`),
//! а затвор над карточкой поднят на `extra_height_pt`, как у белой карточки. Все вертикали отсчитываются
//! от ВЕРХА карточки.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::widgets_config::CardLayout;

/// Ошибка раскладки карточки выдержки и ISO.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ManualExposureLayoutError {
    /// Число должно быть конечным и > 0.
    #[error("значение раскладки ручной экспозиции {field} должно быть конечным и > 0, получено {value}")]
    NotPositive { field: &'static str, value: f64 },
    /// Число должно быть конечным и >= 0.
    #[error("значение раскладки ручной экспозиции {field} должно быть конечным и >= 0, получено {value}")]
    Negative { field: &'static str, value: f64 },
    /// Ряд касания ниже минимальной цели касания (HIG: 44 pt).
    #[error("зона касания {row} ниже минимума: {height_pt} pt < {minimum_pt} pt")]
    TouchTooShort {
        row: &'static str,
        height_pt: f64,
        minimum_pt: f64,
    },
    /// Два соседних ряда налезают друг на друга по вертикали.
    #[error(
        "ряды {upper} и {lower} налезают друг на друга: низ верхнего {upper_bottom_pt} pt, верх нижнего {lower_top_pt} pt"
    )]
    RowsOverlap {
        upper: &'static str,
        lower: &'static str,
        upper_bottom_pt: f64,
        lower_top_pt: f64,
    },
    /// Ряд выходит за верх карточки.
    #[error("ряд {row} выходит за верх карточки: верх {top_pt} pt")]
    RowAboveCard { row: &'static str, top_pt: f64 },
    /// Нижняя линейка заходит в полосу системного жеста.
    #[error(
        "нижняя линейка заходит в полосу системного жеста: низ {ruler_bottom_pt} pt от верха, допустимо до {limit_pt} pt"
    )]
    RulerInGestureBand { ruler_bottom_pt: f64, limit_pt: f64 },
    /// Затвор при открытой карточке поднят меньше, чем выросла карточка.
    #[error("затвор поднят дополнительно на {shutter_extra_pt} pt, карточка выросла на {card_extra_pt} pt: наезд")]
    ShutterCollides { shutter_extra_pt: f64, card_extra_pt: f64 },
    /// Размер памяти эха шкалы должен быть не меньше 1.
    #[error("память эха шкалы должна вмещать хотя бы одно значение")]
    EmptyEchoMemory,
    /// Кнопка `Auto` слева выходит за край карточки или залезает на линейку.
    #[error(
        "кнопка Auto слева [{left_pt}, {right_pt}] не помещается между краем карточки {card_left_pt} и линейкой {ruler_left_pt}"
    )]
    AutoOverlapsRulerOrEdge {
        left_pt: f64,
        right_pt: f64,
        card_left_pt: f64,
        ruler_left_pt: f64,
    },
}

/// Раскладка карточки «Выдержка + ISO» и правила слежения её шкал за фактами.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ManualExposureCardLayout {
    /// На сколько pt карточка «Выдержка + ISO» выше обычной (`183.1 + 52.0 = 235.1 pt`). `[estimate]` 52.
    pub extra_height_pt: f64,
    /// На сколько pt выше обычного подъёма поднимается ряд затвора (`100 + 52 = 152 pt`). `[estimate]` 52.
    pub raised_shutter_extra_pt: f64,
    /// Минимальная зона касания, pt. `[doc]` 44: цель касания HIG.
    pub min_touch_pt: f64,
    /// Полоса системного жеста снизу экрана, pt. `[estimate]` 53.8: нижняя линейка обязана лежать строго выше.
    pub system_gesture_band_pt: f64,

    /// Центр строки заголовка выдержки от верха карточки (`[×]   SHUTTER 1/20   [Auto]`). `[estimate]` 34.
    pub shutter_header_center_from_top_pt: f64,
    /// Высота зоны касания строки заголовка выдержки. `[estimate]` 44.
    pub header_touch_height_pt: f64,
    /// Центр линейки выдержки от верха карточки. `[estimate]` 78.
    pub shutter_ruler_center_from_top_pt: f64,
    /// Центр строки заголовка ISO от верха карточки (`[M]   ISO 400   [Auto]`). `[estimate]` 122.
    pub iso_header_center_from_top_pt: f64,
    /// Центр линейки ISO от верха карточки. `[estimate]` 166.
    pub iso_ruler_center_from_top_pt: f64,
    /// Высота зоны касания каждой из двух линеек. `[estimate]` 44.
    pub ruler_touch_height_pt: f64,

    /// Ширина зоны касания кнопки `Auto` слева от каждой линейки, pt. `[estimate]` 56.
    pub auto_button_touch_width_pt: f64,
    /// Размер иконки `Auto` (волшебная палочка как в карточке белого), pt. `[doc]` 20.
    pub auto_icon_size_pt: f64,
    /// Смещение иконки `Auto` по Y от центра кнопки, pt. `[estimate]` -9.
    pub auto_icon_offset_pt: f64,
    /// Смещение подписи «Auto» по Y от центра кнопки, pt. `[estimate]` 10.
    pub auto_label_offset_pt: f64,
    /// Ширина каждой из двух линеек (выдержки и ISO), оставляющая слева место под кнопки `Auto`, pt. `[estimate]` 276.
    pub ruler_width_pt: f64,
    /// Зазор между заголовком (`SHUTTER`) и числом (`1/20`) в центре строки, pt. `[estimate]` 10.
    pub header_label_value_gap_pt: f64,

    /// Допуск «шкала уже стоит на значении» в единицах шкалы (`1/3`-стопы). `[estimate]` 0.05.
    pub follow_tolerance_units: f64,
    /// Допуск совпадения пришедшего факта с недавно отправленным значением пальца, `1/3`-стопы. `[estimate]` 0.03.
    pub echo_match_tolerance_units: f64,
    /// Сколько миллисекунд отправленное пальцем значение ещё ждёт подтверждения от HAL. `[estimate]` 600.
    pub echo_memory_ms: f64,
    /// Сколько отправленных значений помнится для гашения эха. `[estimate]` 64.
    pub echo_memory_len: usize,
}

impl Default for ManualExposureCardLayout {
    fn default() -> Self {
        Self {
            extra_height_pt: 52.0,
            raised_shutter_extra_pt: 52.0,
            min_touch_pt: 44.0,
            system_gesture_band_pt: 53.8,
            shutter_header_center_from_top_pt: 34.0,
            header_touch_height_pt: 44.0,
            shutter_ruler_center_from_top_pt: 78.0,
            iso_header_center_from_top_pt: 122.0,
            iso_ruler_center_from_top_pt: 166.0,
            ruler_touch_height_pt: 44.0,
            auto_button_touch_width_pt: 56.0,
            auto_icon_size_pt: 20.0,
            auto_icon_offset_pt: -9.0,
            auto_label_offset_pt: 10.0,
            ruler_width_pt: 276.0,
            header_label_value_gap_pt: 10.0,
            follow_tolerance_units: 0.05,
            echo_match_tolerance_units: 0.03,
            echo_memory_ms: 600.0,
            echo_memory_len: 64,
        }
    }
}

impl ManualExposureCardLayout {
    /// Полная высота карточки, pt.
    pub fn card_height_pt(&self, card: &CardLayout) -> f64 {
        card.height_pt + self.extra_height_pt
    }

    /// Центр кнопки `×` от верха карточки: на одной высоте с шапкой выдержки.
    pub fn close_center_from_top_pt(&self) -> f64 {
        self.shutter_header_center_from_top_pt
    }

    /// Проверяет, что ряды не наезжают друг на друга, цели касания ≥ `min_touch_pt`,
    /// нижняя линейка над полосой системного жеста, а затвор над карточкой поднят достаточно высоко.
    pub fn validate(&self, card: &CardLayout) -> Result<(), ManualExposureLayoutError> {
        let positives = [
            ("extra_height_pt", self.extra_height_pt),
            ("min_touch_pt", self.min_touch_pt),
            (
                "shutter_header_center_from_top_pt",
                self.shutter_header_center_from_top_pt,
            ),
            ("header_touch_height_pt", self.header_touch_height_pt),
            (
                "shutter_ruler_center_from_top_pt",
                self.shutter_ruler_center_from_top_pt,
            ),
            ("iso_header_center_from_top_pt", self.iso_header_center_from_top_pt),
            ("iso_ruler_center_from_top_pt", self.iso_ruler_center_from_top_pt),
            ("ruler_touch_height_pt", self.ruler_touch_height_pt),
            ("auto_button_touch_width_pt", self.auto_button_touch_width_pt),
            ("auto_icon_size_pt", self.auto_icon_size_pt),
            ("ruler_width_pt", self.ruler_width_pt),
            ("header_label_value_gap_pt", self.header_label_value_gap_pt),
            ("follow_tolerance_units", self.follow_tolerance_units),
            ("echo_match_tolerance_units", self.echo_match_tolerance_units),
            ("echo_memory_ms", self.echo_memory_ms),
        ];
        for (field, value) in positives {
            if !(value.is_finite() && value > 0.0) {
                return Err(ManualExposureLayoutError::NotPositive { field, value });
            }
        }
        for (field, value) in [
            ("raised_shutter_extra_pt", self.raised_shutter_extra_pt),
            ("system_gesture_band_pt", self.system_gesture_band_pt),
        ] {
            if !(value.is_finite() && value >= 0.0) {
                return Err(ManualExposureLayoutError::Negative { field, value });
            }
        }
        for (field, value) in [
            ("auto_icon_offset_pt", self.auto_icon_offset_pt),
            ("auto_label_offset_pt", self.auto_label_offset_pt),
        ] {
            if !value.is_finite() {
                return Err(ManualExposureLayoutError::NotPositive { field, value });
            }
        }
        if self.echo_memory_len == 0 {
            return Err(ManualExposureLayoutError::EmptyEchoMemory);
        }
        let auto_left = card.left_button.offset_from_center_x_pt - self.auto_button_touch_width_pt * 0.5;
        let auto_right = card.left_button.offset_from_center_x_pt + self.auto_button_touch_width_pt * 0.5;
        let card_left = -card.width_pt * 0.5;
        let ruler_left = -self.ruler_width_pt * 0.5;
        if auto_left < card_left || auto_right > ruler_left {
            return Err(ManualExposureLayoutError::AutoOverlapsRulerOrEdge {
                left_pt: auto_left,
                right_pt: auto_right,
                card_left_pt: card_left,
                ruler_left_pt: ruler_left,
            });
        }
        if self.raised_shutter_extra_pt < self.extra_height_pt {
            return Err(ManualExposureLayoutError::ShutterCollides {
                shutter_extra_pt: self.raised_shutter_extra_pt,
                card_extra_pt: self.extra_height_pt,
            });
        }
        let rows = [
            (
                "shutter_header",
                self.shutter_header_center_from_top_pt,
                self.header_touch_height_pt,
            ),
            (
                "shutter_ruler",
                self.shutter_ruler_center_from_top_pt,
                self.ruler_touch_height_pt,
            ),
            (
                "iso_header",
                self.iso_header_center_from_top_pt,
                self.header_touch_height_pt,
            ),
            (
                "iso_ruler",
                self.iso_ruler_center_from_top_pt,
                self.ruler_touch_height_pt,
            ),
        ];
        for (name, center, height) in rows {
            if height < self.min_touch_pt {
                return Err(ManualExposureLayoutError::TouchTooShort {
                    row: name,
                    height_pt: height,
                    minimum_pt: self.min_touch_pt,
                });
            }
            let top = center - height * 0.5;
            if top < 0.0 {
                return Err(ManualExposureLayoutError::RowAboveCard { row: name, top_pt: top });
            }
        }
        for pair in rows.windows(2) {
            let (upper_name, upper_center, upper_height) = pair[0];
            let (lower_name, lower_center, lower_height) = pair[1];
            let upper_bottom = upper_center + upper_height * 0.5;
            let lower_top = lower_center - lower_height * 0.5;
            if upper_bottom > lower_top {
                return Err(ManualExposureLayoutError::RowsOverlap {
                    upper: upper_name,
                    lower: lower_name,
                    upper_bottom_pt: upper_bottom,
                    lower_top_pt: lower_top,
                });
            }
        }
        let iso_ruler_bottom = self.iso_ruler_center_from_top_pt + self.ruler_touch_height_pt * 0.5;
        let limit_pt = self.card_height_pt(card) - (self.system_gesture_band_pt - card.bottom_inset_pt).max(0.0);
        if iso_ruler_bottom > limit_pt {
            return Err(ManualExposureLayoutError::RulerInGestureBand {
                ruler_bottom_pt: iso_ruler_bottom,
                limit_pt,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_manual_exposure_card_layout_passes_validation() {
        let card = CardLayout::default();
        let layout = ManualExposureCardLayout::default();
        assert_eq!(layout.validate(&card), Ok(()));
    }

    #[test]
    fn overlapping_rows_and_gesture_band_violations_are_rejected() {
        let card = CardLayout::default();
        let overlap = ManualExposureCardLayout {
            shutter_ruler_center_from_top_pt: 60.0,
            ..Default::default()
        };
        assert!(matches!(
            overlap.validate(&card),
            Err(ManualExposureLayoutError::RowsOverlap { .. })
        ));

        let in_band = ManualExposureCardLayout {
            iso_ruler_center_from_top_pt: 175.0,
            ..Default::default()
        };
        assert!(matches!(
            in_band.validate(&card),
            Err(ManualExposureLayoutError::RulerInGestureBand { .. })
        ));

        let wide_ruler = ManualExposureCardLayout {
            ruler_width_pt: 320.0,
            ..Default::default()
        };
        assert!(matches!(
            wide_ruler.validate(&card),
            Err(ManualExposureLayoutError::AutoOverlapsRulerOrEdge { .. })
        ));
    }
}
