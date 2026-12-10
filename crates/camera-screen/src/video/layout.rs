//! Раскладка элементов видеорежима и QuickTake в координатах эталонного iPhone (pt)
//! с привязкой к низу и защитой безопасной зоны (`safe_area` `14k`).

use serde::{Deserialize, Serialize};
use thiserror::Error;
use ui_core::geometry::{Point, Rect, Size};

use crate::widgets_config::{BottomLayout, CardLayout};

/// Ошибка проверки чисел раскладки видеорежима.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum VideoUiLayoutError {
    /// Значение должно быть конечным и строго больше нуля.
    #[error("значение видео-раскладки {field} должно быть конечным и > 0, получено {value}")]
    NotPositive { field: &'static str, value: f64 },
    /// Доля должна лежать в `(0, 1]`.
    #[error("доля видео-раскладки {field} должна лежать в (0, 1], получено {value}")]
    InvalidFraction { field: &'static str, value: f64 },
    /// Цель касания меньше минимальной 44 pt (HIG).
    #[error("цель касания {element} ({size_pt} pt) меньше минимума {minimum_pt} pt")]
    TouchTooSmall {
        element: &'static str,
        size_pt: f64,
        minimum_pt: f64,
    },
    /// Две соседние кнопки на одной строке перекрываются.
    #[error("элементы {left} и {right} перекрываются по горизонтали: {left_max_pt:.1} > {right_min_pt:.1}")]
    HorizontalOverlap {
        left: &'static str,
        right: &'static str,
        left_max_pt: f64,
        right_min_pt: f64,
    },
}

/// Сколько значков статуса помещается справа на верхней панели VIDEO в покое (`Torch`, `EV`). Состояние
/// `Dual-Cam` показывает своя кнопка рядом с плашкой формата, поэтому отдельного значка у него нет.
pub const RIGHT_STATUS_BADGE_SLOTS: usize = 2;

/// Строки верхнего поповера настроек видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoPopoverRow {
    Resolution,
    Fps,
    Color,
    ViewAssist,
}

/// Числа раскладки элементов режима `VIDEO` и `QuickTake`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoUiLayout {
    /// Центр верхней панели видео от верха эталона (pt). `[measured: C]` 102,7.
    pub top_bar_center_y_pt: f64,
    /// Минимальный отступ сверху от края безопасной зоны (вырез/статусбар), pt. `[estimate]` 8,0.
    pub safe_top_margin_pt: f64,
    /// Отступ плашки формата слева, pt. `[estimate]` 12,0.
    pub format_pill_left_pt: f64,
    /// Ширина плашки формата (`4K · 60 · LOG · VA`), pt. `[estimate]` 136,0.
    pub format_pill_width_pt: f64,
    /// Визуальная высота плашки формата, pt. `[measured: R00 t=2.0]` 34,0.
    pub format_pill_height_pt: f64,
    /// Высота зоны касания плашки формата, pt. `[doc]` 44,0.
    pub format_pill_touch_height_pt: f64,
    /// Зазор между плашкой формата и кнопкой `Dual-Cam`, pt. `[estimate]` 4,0.
    pub dual_cam_button_gap_pt: f64,
    /// Сторона зоны касания кнопки `Dual-Cam` (рядом с плашкой формата), pt. `[doc]` 44,0.
    pub dual_cam_button_touch_pt: f64,
    /// Диаметр стеклянного круга кнопки `Dual-Cam` (по высоте плашки формата), pt. `[estimate]` 34,0.
    pub dual_cam_button_diameter_pt: f64,
    /// Зазор между кнопкой `Dual-Cam` и плашкой остатка места, pt. `[estimate]` 8,0.
    pub storage_badge_gap_pt: f64,
    /// Ширина плашки остатка места / USB, pt. `[estimate]` 90,0.
    pub storage_badge_width_pt: f64,
    /// Высота плашки остатка места / USB, pt. `[estimate]` 28,0.
    pub storage_badge_height_pt: f64,
    /// Отступ правых значков статуса от правого края, pt. `[estimate]` 12,0.
    pub right_badge_right_pt: f64,
    /// Шаг правых значков статуса (Torch / Dual-Cam / EV), pt. `[estimate]` 46,0.
    pub right_badge_pitch_pt: f64,
    /// Сторона касания правого значка статуса, pt. `[doc]` 44,0.
    pub right_badge_touch_pt: f64,
    /// Ширина красной капсулы таймера `00:00:00`, pt. `[estimate]` 116,0.
    pub timer_pill_width_pt: f64,
    /// Высота красной капсулы таймера, pt. `[estimate]` 32,0.
    pub timer_pill_height_pt: f64,
    /// Зазор между таймером и остатком места во время записи, pt. `[estimate]` 8,0.
    pub timer_storage_gap_pt: f64,

    /// Ширина поповера формата видео, pt. `[measured: R00 t=124.0]` 423,7.
    pub format_popover_width_pt: f64,
    /// Верх поповера в эталонных координатах iPhone, pt. `[measured: R00 t=124.0]` 91,7.
    pub format_popover_top_reference_pt: f64,
    /// Высота одной строки поповера (и цели касания), pt. `[doc]` 44,0.
    pub format_popover_row_height_pt: f64,
    /// Вертикальные внутренние отступы поповера, pt. `[estimate]` 10,0.
    pub format_popover_vertical_padding_pt: f64,
    /// Скругление углов поповера, pt. `[estimate]` 24,0.
    pub format_popover_corner_radius_pt: f64,
    /// Позиция X левого края заголовка строки в поповере, pt. `[estimate]` 20,0.
    pub format_popover_label_x_pt: f64,
    /// Позиция X левого края первой опции в строке поповера, pt. `[estimate]` 122,0.
    pub format_popover_options_start_x_pt: f64,
    /// Ширина зоны касания одной опции поповера, pt. `[estimate]` 68,0.
    pub format_popover_option_width_pt: f64,
    /// Шаг центров опций поповера, pt. `[estimate]` 72,0.
    pub format_popover_option_pitch_pt: f64,

    /// Диаметр боковых кнопок записи (`Pause/Resume` и `Photo`), pt. `[estimate]` 48,0.
    pub side_button_diameter_pt: f64,
    /// Центр кнопки `Pause/Resume` по X, pt. `[estimate]` 57,7 (на оси миниатюры).
    pub pause_button_center_x_pt: f64,
    /// Центр кнопки `Photo` во время записи по X, pt. `[estimate]` 382,0 (на оси переворота).
    pub photo_button_center_x_pt: f64,
    /// Диаметр белого диска внутри кнопки `Photo` во время записи, pt. `[estimate]` 34,0.
    pub photo_inner_disc_diameter_pt: f64,
    /// Размер иконки внутри боковых кнопок и замка QuickTake, pt. `[estimate]` 22,0.
    pub side_icon_size_pt: f64,

    /// Время удержания затвора в `PHOTO` для старта QuickTake, мс. `[estimate]` 400.
    pub quicktake_hold_duration_ms: u32,
    /// Допустимое смещение пальца до старта удержания QuickTake, pt. `[estimate]` 12,0.
    pub quicktake_allowable_movement_pt: f64,
    /// Длина пути от центра затвора до центра замка QuickTake вправо, pt. `[estimate]` 108,0.
    pub quicktake_track_length_pt: f64,
    /// Высота капсулы дорожки замка QuickTake, pt. `[estimate]` 56,0.
    pub quicktake_track_height_pt: f64,
    /// Доля длины дорожки, после которой QuickTake фиксируется на замке. `[estimate]` 0,72.
    pub quicktake_lock_threshold_fraction: f64,

    /// Надбавка высоты карточки `Выдержка + ISO` в режиме `VIDEO` под 4 чипа пресетов, pt. `[estimate]` 44,0.
    pub manual_presets_extra_height_pt: f64,
    /// Центр ряда чипов выдержки от верха карточки `Выдержка + ISO`, pt. `[estimate]` 78,0.
    pub manual_presets_row_center_from_top_pt: f64,
    /// Визуальная ширина чипа пресета выдержки, pt. `[estimate]` 78,0.
    pub manual_presets_chip_width_pt: f64,
    /// Визуальная высота чипа пресета выдержки, pt. `[estimate]` 32,0.
    pub manual_presets_chip_height_pt: f64,
    /// Высота зоны касания чипа пресета, pt. `[doc]` 44,0.
    pub manual_presets_touch_height_pt: f64,
    /// Шаг центров 4 чипов пресетов выдержки, pt. `[estimate]` 86,0.
    pub manual_presets_chip_pitch_pt: f64,
}

impl Default for VideoUiLayout {
    fn default() -> Self {
        Self {
            top_bar_center_y_pt: 102.7,
            safe_top_margin_pt: 8.0,
            format_pill_left_pt: 12.0,
            format_pill_width_pt: 136.0,
            format_pill_height_pt: 34.0,
            format_pill_touch_height_pt: 44.0,
            dual_cam_button_gap_pt: 4.0,
            dual_cam_button_touch_pt: 44.0,
            dual_cam_button_diameter_pt: 34.0,
            storage_badge_gap_pt: 8.0,
            storage_badge_width_pt: 90.0,
            storage_badge_height_pt: 28.0,
            right_badge_right_pt: 12.0,
            right_badge_pitch_pt: 46.0,
            right_badge_touch_pt: 44.0,
            timer_pill_width_pt: 116.0,
            timer_pill_height_pt: 32.0,
            timer_storage_gap_pt: 8.0,
            format_popover_width_pt: 423.7,
            format_popover_top_reference_pt: 91.7,
            format_popover_row_height_pt: 44.0,
            format_popover_vertical_padding_pt: 10.0,
            format_popover_corner_radius_pt: 24.0,
            format_popover_label_x_pt: 20.0,
            format_popover_options_start_x_pt: 122.0,
            format_popover_option_width_pt: 68.0,
            format_popover_option_pitch_pt: 72.0,
            side_button_diameter_pt: 48.0,
            pause_button_center_x_pt: 57.7,
            photo_button_center_x_pt: 382.0,
            photo_inner_disc_diameter_pt: 34.0,
            side_icon_size_pt: 22.0,
            quicktake_hold_duration_ms: 400,
            quicktake_allowable_movement_pt: 12.0,
            quicktake_track_length_pt: 108.0,
            quicktake_track_height_pt: 56.0,
            quicktake_lock_threshold_fraction: 0.72,
            manual_presets_extra_height_pt: 44.0,
            manual_presets_row_center_from_top_pt: 78.0,
            manual_presets_chip_width_pt: 78.0,
            manual_presets_chip_height_pt: 32.0,
            manual_presets_touch_height_pt: 44.0,
            manual_presets_chip_pitch_pt: 86.0,
        }
    }
}

impl VideoUiLayout {
    /// Проверяет корректность всех размеров, целей касания (≥ 44 pt) и отсутствия нахлёстов.
    pub fn validate(&self, bottom: &BottomLayout, card: &CardLayout) -> Result<(), VideoUiLayoutError> {
        let positives = [
            ("top_bar_center_y_pt", self.top_bar_center_y_pt),
            ("safe_top_margin_pt", self.safe_top_margin_pt),
            ("format_pill_left_pt", self.format_pill_left_pt),
            ("format_pill_width_pt", self.format_pill_width_pt),
            ("format_pill_height_pt", self.format_pill_height_pt),
            ("format_pill_touch_height_pt", self.format_pill_touch_height_pt),
            ("dual_cam_button_gap_pt", self.dual_cam_button_gap_pt),
            ("dual_cam_button_touch_pt", self.dual_cam_button_touch_pt),
            ("dual_cam_button_diameter_pt", self.dual_cam_button_diameter_pt),
            ("storage_badge_gap_pt", self.storage_badge_gap_pt),
            ("storage_badge_width_pt", self.storage_badge_width_pt),
            ("storage_badge_height_pt", self.storage_badge_height_pt),
            ("right_badge_right_pt", self.right_badge_right_pt),
            ("right_badge_pitch_pt", self.right_badge_pitch_pt),
            ("right_badge_touch_pt", self.right_badge_touch_pt),
            ("timer_pill_width_pt", self.timer_pill_width_pt),
            ("timer_pill_height_pt", self.timer_pill_height_pt),
            ("timer_storage_gap_pt", self.timer_storage_gap_pt),
            ("format_popover_width_pt", self.format_popover_width_pt),
            ("format_popover_top_reference_pt", self.format_popover_top_reference_pt),
            ("format_popover_row_height_pt", self.format_popover_row_height_pt),
            (
                "format_popover_vertical_padding_pt",
                self.format_popover_vertical_padding_pt,
            ),
            ("format_popover_corner_radius_pt", self.format_popover_corner_radius_pt),
            ("format_popover_label_x_pt", self.format_popover_label_x_pt),
            (
                "format_popover_options_start_x_pt",
                self.format_popover_options_start_x_pt,
            ),
            ("format_popover_option_width_pt", self.format_popover_option_width_pt),
            ("format_popover_option_pitch_pt", self.format_popover_option_pitch_pt),
            ("side_button_diameter_pt", self.side_button_diameter_pt),
            ("pause_button_center_x_pt", self.pause_button_center_x_pt),
            ("photo_button_center_x_pt", self.photo_button_center_x_pt),
            ("photo_inner_disc_diameter_pt", self.photo_inner_disc_diameter_pt),
            ("side_icon_size_pt", self.side_icon_size_pt),
            ("quicktake_allowable_movement_pt", self.quicktake_allowable_movement_pt),
            ("quicktake_track_length_pt", self.quicktake_track_length_pt),
            ("quicktake_track_height_pt", self.quicktake_track_height_pt),
            ("manual_presets_extra_height_pt", self.manual_presets_extra_height_pt),
            (
                "manual_presets_row_center_from_top_pt",
                self.manual_presets_row_center_from_top_pt,
            ),
            ("manual_presets_chip_width_pt", self.manual_presets_chip_width_pt),
            ("manual_presets_chip_height_pt", self.manual_presets_chip_height_pt),
            ("manual_presets_touch_height_pt", self.manual_presets_touch_height_pt),
            ("manual_presets_chip_pitch_pt", self.manual_presets_chip_pitch_pt),
        ];
        for (field, value) in positives {
            if !(value.is_finite() && value > 0.0) {
                return Err(VideoUiLayoutError::NotPositive { field, value });
            }
        }
        if self.quicktake_hold_duration_ms == 0 {
            return Err(VideoUiLayoutError::NotPositive {
                field: "quicktake_hold_duration_ms",
                value: 0.0,
            });
        }
        if !(self.quicktake_lock_threshold_fraction.is_finite()
            && self.quicktake_lock_threshold_fraction > 0.0
            && self.quicktake_lock_threshold_fraction <= 1.0)
        {
            return Err(VideoUiLayoutError::InvalidFraction {
                field: "quicktake_lock_threshold_fraction",
                value: self.quicktake_lock_threshold_fraction,
            });
        }
        for (element, size_pt) in [
            ("format_pill_touch_height_pt", self.format_pill_touch_height_pt),
            ("right_badge_touch_pt", self.right_badge_touch_pt),
            ("dual_cam_button_touch_pt", self.dual_cam_button_touch_pt),
            ("format_popover_row_height_pt", self.format_popover_row_height_pt),
            ("side_button_diameter_pt", self.side_button_diameter_pt),
            ("manual_presets_touch_height_pt", self.manual_presets_touch_height_pt),
        ] {
            if size_pt < 44.0 {
                return Err(VideoUiLayoutError::TouchTooSmall {
                    element,
                    size_pt,
                    minimum_pt: 44.0,
                });
            }
        }
        // Ряд слева направо: плашка формата → кнопка `Dual-Cam` → плашка остатка → значки статуса справа.
        let dual_cam_left = self.dual_cam_button_left_pt();
        let pill_right = self.format_pill_left_pt + self.format_pill_width_pt;
        if pill_right > dual_cam_left {
            return Err(VideoUiLayoutError::HorizontalOverlap {
                left: "format_pill",
                right: "dual_cam_button",
                left_max_pt: pill_right,
                right_min_pt: dual_cam_left,
            });
        }
        let storage_right = self.storage_badge_left_pt() + self.storage_badge_width_pt;
        // Самый левый занятый слот значков статуса на эталонной ширине 440 pt (слоты считаются справа).
        let leftmost_right_badge = 440.0
            - self.right_badge_right_pt
            - self.right_badge_touch_pt
            - self.right_badge_pitch_pt * (RIGHT_STATUS_BADGE_SLOTS - 1) as f64;
        if storage_right > leftmost_right_badge {
            return Err(VideoUiLayoutError::HorizontalOverlap {
                left: "storage_badge",
                right: "leftmost_right_badge",
                left_max_pt: storage_right,
                right_min_pt: leftmost_right_badge,
            });
        }
        let pause_right = self.pause_button_center_x_pt + self.side_button_diameter_pt * 0.5;
        let shutter_left = bottom.shutter_center_x_pt - 40.05;
        if pause_right > shutter_left {
            return Err(VideoUiLayoutError::HorizontalOverlap {
                left: "pause_button",
                right: "shutter",
                left_max_pt: pause_right,
                right_min_pt: shutter_left,
            });
        }
        let shutter_right = bottom.shutter_center_x_pt + 40.05;
        let photo_left = self.photo_button_center_x_pt - self.side_button_diameter_pt * 0.5;
        if shutter_right > photo_left {
            return Err(VideoUiLayoutError::HorizontalOverlap {
                left: "shutter",
                right: "photo_button",
                left_max_pt: shutter_right,
                right_min_pt: photo_left,
            });
        }
        let chips_width = self.manual_presets_chip_pitch_pt * 3.0 + self.manual_presets_chip_width_pt;
        if chips_width > card.width_pt - 16.0 {
            return Err(VideoUiLayoutError::HorizontalOverlap {
                left: "manual_shutter_presets",
                right: "card_right_edge",
                left_max_pt: chips_width,
                right_min_pt: card.width_pt - 16.0,
            });
        }
        Ok(())
    }

    /// Y центра верхней панели с учётом сдвига вниз и безопасной зоны сверху (`14k`).
    pub fn top_bar_center_y(&self, bottom_shift_pt: f64, safe_top_pt: f64) -> f64 {
        let min_center = safe_top_pt + self.safe_top_margin_pt + self.format_pill_touch_height_pt * 0.5;
        (self.top_bar_center_y_pt + bottom_shift_pt).max(min_center)
    }

    /// Прямоугольник плашки формата `4K · 60` (зона касания высотой `>= 44 pt`).
    pub fn format_pill_touch_rect(&self, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let cy = self.top_bar_center_y(bottom_shift_pt, safe_top_pt);
        Rect::from_xywh(
            self.format_pill_left_pt,
            cy - self.format_pill_touch_height_pt * 0.5,
            self.format_pill_width_pt,
            self.format_pill_touch_height_pt,
        )
    }

    /// Визуальная капсула плашки формата `4K · 60`.
    pub fn format_pill_visual_rect(&self, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let cy = self.top_bar_center_y(bottom_shift_pt, safe_top_pt);
        Rect::from_xywh(
            self.format_pill_left_pt,
            cy - self.format_pill_height_pt * 0.5,
            self.format_pill_width_pt,
            self.format_pill_height_pt,
        )
    }

    /// Зона касания кнопки `Dual-Cam` в покое (сразу справа от плашки формата, решение владельца).
    pub fn dual_cam_button_touch_rect(&self, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let cy = self.top_bar_center_y(bottom_shift_pt, safe_top_pt);
        Rect::from_xywh(
            self.dual_cam_button_left_pt(),
            cy - self.dual_cam_button_touch_pt * 0.5,
            self.dual_cam_button_touch_pt,
            self.dual_cam_button_touch_pt,
        )
    }

    /// Видимый стеклянный круг кнопки `Dual-Cam` (по центру зоны касания).
    pub fn dual_cam_button_visual_rect(&self, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let touch = self.dual_cam_button_touch_rect(bottom_shift_pt, safe_top_pt);
        Rect::centered_at(
            touch.center(),
            Size::new(self.dual_cam_button_diameter_pt, self.dual_cam_button_diameter_pt),
        )
    }

    fn dual_cam_button_left_pt(&self) -> f64 {
        self.format_pill_left_pt + self.format_pill_width_pt + self.dual_cam_button_gap_pt
    }

    fn storage_badge_left_pt(&self) -> f64 {
        self.dual_cam_button_left_pt() + self.dual_cam_button_touch_pt + self.storage_badge_gap_pt
    }

    /// Плашка остатка памяти / `USB` в покое (справа от кнопки `Dual-Cam`).
    pub fn idle_storage_badge_rect(&self, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let cy = self.top_bar_center_y(bottom_shift_pt, safe_top_pt);
        Rect::from_xywh(
            self.storage_badge_left_pt(),
            cy - self.storage_badge_height_pt * 0.5,
            self.storage_badge_width_pt,
            self.storage_badge_height_pt,
        )
    }

    /// Слот значка статуса справа (индекс 0 — самый правый).
    pub fn right_status_badge_rect(
        &self,
        screen_width_pt: f64,
        bottom_shift_pt: f64,
        safe_top_pt: f64,
        slot: usize,
    ) -> Rect {
        let cy = self.top_bar_center_y(bottom_shift_pt, safe_top_pt);
        let cx = screen_width_pt
            - self.right_badge_right_pt
            - self.right_badge_touch_pt * 0.5
            - (slot as f64) * self.right_badge_pitch_pt;
        Rect::centered_at(
            Point::new(cx, cy),
            Size::new(self.right_badge_touch_pt, self.right_badge_touch_pt),
        )
    }

    /// Красная капсула таймера `00:00:00` во время записи.
    pub fn recording_timer_rect(&self, screen_width_pt: f64, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let cy = self.top_bar_center_y(bottom_shift_pt, safe_top_pt);
        Rect::centered_at(
            Point::new(screen_width_pt * 0.5, cy),
            Size::new(self.timer_pill_width_pt, self.timer_pill_height_pt),
        )
    }

    /// Плашка остатка места рядом с таймером во время записи (`A2`).
    pub fn recording_storage_badge_rect(&self, screen_width_pt: f64, bottom_shift_pt: f64, safe_top_pt: f64) -> Rect {
        let timer = self.recording_timer_rect(screen_width_pt, bottom_shift_pt, safe_top_pt);
        Rect::from_xywh(
            timer.max_x() + self.timer_storage_gap_pt,
            timer.center().y - self.storage_badge_height_pt * 0.5,
            self.storage_badge_width_pt,
            self.storage_badge_height_pt,
        )
    }

    /// Рамка выпадающего поповера формата видео (`3` или `4` строки).
    pub fn format_popover_rect(
        &self,
        screen_width_pt: f64,
        bottom_shift_pt: f64,
        safe_top_pt: f64,
        row_count: usize,
    ) -> Rect {
        let min_top = safe_top_pt + self.safe_top_margin_pt;
        let top = (self.format_popover_top_reference_pt + bottom_shift_pt).max(min_top);
        let rows = row_count.max(1) as f64;
        let height = self.format_popover_vertical_padding_pt * 2.0 + rows * self.format_popover_row_height_pt;
        Rect::from_xywh(
            (screen_width_pt - self.format_popover_width_pt) * 0.5,
            top,
            self.format_popover_width_pt,
            height,
        )
    }

    /// Центр подписи заголовка строки поповера (`RESOLUTION`, `FPS`, `COLOR`, `ASSIST`).
    pub fn format_popover_row_label_center(&self, popover: Rect, row_index: usize) -> Point {
        let y = popover.min_y()
            + self.format_popover_vertical_padding_pt
            + (row_index as f64 + 0.5) * self.format_popover_row_height_pt;
        Point::new(popover.min_x() + self.format_popover_label_x_pt, y)
    }

    /// Зона касания кнопки-варианта в строке поповера формата.
    pub fn format_popover_option_rect(&self, popover: Rect, row_index: usize, col_index: usize) -> Rect {
        let cy = popover.min_y()
            + self.format_popover_vertical_padding_pt
            + (row_index as f64 + 0.5) * self.format_popover_row_height_pt;
        let cx = popover.min_x()
            + self.format_popover_options_start_x_pt
            + self.format_popover_option_width_pt * 0.5
            + (col_index as f64) * self.format_popover_option_pitch_pt;
        Rect::centered_at(
            Point::new(cx, cy),
            Size::new(self.format_popover_option_width_pt, self.format_popover_row_height_pt),
        )
    }

    /// Кнопка `Pause / Resume` слева от затвора.
    pub fn pause_button_rect(&self, bottom: &BottomLayout, bottom_shift_pt: f64) -> Rect {
        Rect::centered_at(
            Point::new(
                self.pause_button_center_x_pt,
                bottom.shutter_center_y_pt + bottom_shift_pt,
            ),
            Size::new(self.side_button_diameter_pt, self.side_button_diameter_pt),
        )
    }

    /// Кнопка `Photo` справа от затвора во время записи.
    pub fn photo_button_rect(&self, bottom: &BottomLayout, bottom_shift_pt: f64) -> Rect {
        Rect::centered_at(
            Point::new(
                self.photo_button_center_x_pt,
                bottom.shutter_center_y_pt + bottom_shift_pt,
            ),
            Size::new(self.side_button_diameter_pt, self.side_button_diameter_pt),
        )
    }

    /// Дорожка замка QuickTake справа от затвора.
    pub fn quicktake_track_rect(&self, bottom: &BottomLayout, bottom_shift_pt: f64) -> Rect {
        let cy = bottom.shutter_center_y_pt + bottom_shift_pt;
        let start_x = bottom.shutter_center_x_pt;
        let width = self.quicktake_track_length_pt + self.side_button_diameter_pt * 0.5 + 4.0;
        Rect::from_xywh(
            start_x,
            cy - self.quicktake_track_height_pt * 0.5,
            width,
            self.quicktake_track_height_pt,
        )
    }

    /// Порог сдвига вправо (pt) для фиксации QuickTake на замке.
    pub fn quicktake_lock_threshold_pt(&self) -> f64 {
        self.quicktake_track_length_pt * self.quicktake_lock_threshold_fraction
    }

    /// Зона касания чипа `index` (`0..4`) быстрого пресета выдержки внутри карточки `card_rect`.
    pub fn manual_preset_chip_rect(&self, card_rect: Rect, index: usize) -> Rect {
        let offset = (index as f64) - 1.5;
        let cx = card_rect.center().x + offset * self.manual_presets_chip_pitch_pt;
        let cy = card_rect.min_y() + self.manual_presets_row_center_from_top_pt;
        Rect::centered_at(
            Point::new(cx, cy),
            Size::new(self.manual_presets_chip_width_pt, self.manual_presets_touch_height_pt),
        )
    }
}
