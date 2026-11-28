//! Шапка страницы: «‹ Назад» слева и заголовок по центру (решение 355). Предметной области не знает.
//!
//! * [`HeaderLayout`] — геометрия и подогнанные тексты;
//! * [`NavigationHeader`] — раскладка + нажатие кнопки «назад» (тот же [`crate::button::PressTracker`]).
//!
//! Рисует [`crate::view::navigation_header_items`].

mod header;

pub use header::{HeaderLayout, HeaderPlacement, HeaderSpec, NavigationError, NavigationHeader};
