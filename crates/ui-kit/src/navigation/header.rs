//! Раскладка шапки и механика кнопки «назад».
//!
//! # Правило заголовка
//! Заголовок стоит строго по центру страницы и симметрично отступает от области «назад», поэтому его
//! предельная ширина — `ширина страницы − 2 × (правый край «назад» + зазор)`. Длиннее — сокращается «…»,
//! не налезая на «назад»; нет места даже под «…» — пустой (`FitOutcome::NoRoom`).

use thiserror::Error;
use ui_core::geometry::Rect;
use ui_core::gesture::{GestureData, GestureState};

use crate::button::{ButtonError, ButtonState, PressOutcome, PressTracker};
use crate::environment::PageEnvironment;
use crate::list::PlacedLine;
use crate::tokens::{TextRoleKind, TokenError};
use crate::view::ViewError;

/// Ошибки шапки.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum NavigationError {
    #[error("токены: {0}")]
    Tokens(#[from] TokenError),
    #[error("вёрстка подписи: {0}")]
    View(#[from] ViewError),
    #[error("нажатие «назад»: {0}")]
    Button(#[from] ButtonError),
    /// Ширина или верх страницы не число либо ширина <= 0.
    #[error("ширина {width_pt} или верх {top_pt} страницы некорректны")]
    InvalidPlacement { width_pt: f64, top_pt: f64 },
}

/// Тексты шапки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderSpec<'a> {
    /// Подпись у «‹» («Camera»).
    pub back_label: &'a str,
    pub title: &'a str,
}

/// Где стоит шапка: верх панели (под строкой состояния) и ширина страницы, pt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeaderPlacement {
    pub top_pt: f64,
    pub width_pt: f64,
}

/// Раскладка шапки.
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderLayout {
    /// Панель целиком: на всю ширину, высотой из токенов.
    pub bar: Rect,
    /// Область касания «назад», не меньше 44 × 44 pt.
    pub back_hit: Rect,
    /// Квадрат иконки «‹».
    pub back_icon: Rect,
    pub back_label: PlacedLine,
    pub title: PlacedLine,
}

impl HeaderLayout {
    pub fn compute(
        spec: &HeaderSpec<'_>,
        placement: HeaderPlacement,
        environment: &PageEnvironment<'_>,
    ) -> Result<Self, NavigationError> {
        let tokens = environment.tokens();
        tokens.validate()?;
        let nav = &tokens.navigation;
        if !placement.top_pt.is_finite() || !placement.width_pt.is_finite() || placement.width_pt <= 0.0 {
            return Err(NavigationError::InvalidPlacement {
                width_pt: placement.width_pt,
                top_pt: placement.top_pt,
            });
        }
        let fitter = environment.fitter();
        let bar = Rect::from_xywh(0.0, placement.top_pt, placement.width_pt, nav.bar_height_pt);
        let center_y = bar.center().y;

        let back_icon = Rect::from_xywh(
            nav.back_leading_inset_pt,
            center_y - nav.back_icon_size_pt * 0.5,
            nav.back_icon_size_pt,
            nav.back_icon_size_pt,
        );
        let label_left = back_icon.max_x() + nav.back_icon_gap_pt;
        let label_max = (nav.back_label_max_share * placement.width_pt - label_left).max(0.0);
        let back_label_line = fitter.fit_line(spec.back_label, TextRoleKind::ListBody, label_max)?;
        let hit_width = (label_left + back_label_line.width_pt + nav.back_trailing_inset_pt).max(nav.back_min_hit_pt);
        let hit_height = nav.bar_height_pt.max(nav.back_min_hit_pt);
        let back_hit = Rect::from_xywh(0.0, center_y - hit_height * 0.5, hit_width, hit_height);

        // Заголовок по центру: симметричный запас от «назад» с обеих сторон.
        let title_max = placement.width_pt - 2.0 * (back_hit.max_x() + nav.title_gap_pt);
        let title_line = fitter.fit_line(spec.title, TextRoleKind::NavigationTitle, title_max)?;
        // Пустой заголовок (`NoRoom`) имеет нулевую ширину, поэтому центр остаётся центром.
        let title = PlacedLine {
            left_pt: placement.width_pt * 0.5 - title_line.width_pt * 0.5,
            line: title_line,
            center_y_pt: center_y,
        };
        Ok(Self {
            bar,
            back_hit,
            back_icon,
            back_label: PlacedLine {
                line: back_label_line,
                left_pt: label_left,
                center_y_pt: center_y,
            },
            title,
        })
    }
}

/// Шапка: раскладка и нажатие кнопки «назад».
#[derive(Debug, Clone)]
pub struct NavigationHeader {
    layout: HeaderLayout,
    back_tracker: PressTracker,
}

impl NavigationHeader {
    pub fn new(
        spec: &HeaderSpec<'_>,
        placement: HeaderPlacement,
        environment: &PageEnvironment<'_>,
    ) -> Result<Self, NavigationError> {
        let layout = HeaderLayout::compute(spec, placement, environment)?;
        let back_tracker = PressTracker::new(layout.back_hit, environment.tokens())?;
        Ok(Self { layout, back_tracker })
    }

    pub fn layout(&self) -> &HeaderLayout {
        &self.layout
    }

    /// Область касания «назад», pt.
    pub fn back_frame(&self) -> Rect {
        self.layout.back_hit
    }

    /// Подсвечена ли «назад» пальцем.
    pub fn back_state(&self) -> ButtonState {
        self.back_tracker.state()
    }

    /// Событие `Press` кнопки «назад»: `Activated` — вернуться на уровень выше.
    pub fn handle_back_press(
        &mut self,
        state: GestureState,
        data: GestureData,
    ) -> Result<PressOutcome, NavigationError> {
        Ok(self.back_tracker.handle_press(state, data)?)
    }
}
