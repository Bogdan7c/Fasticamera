//! Вид шапки страницы: иконка «‹» и подпись акцентом, заголовок по центру.
//!
//! Фона у шапки нет: непрозрачную подложку под строкой состояния кладёт страница (она знает, что под
//! шапкой прокручивается содержимое). Нажатая «назад» гасится до `back_pressed_opacity`.

use ui_draw::color::Opacity;
use ui_draw::draw_list::DrawItem;
use ui_draw::icons::IconId;

use super::paint::PagePainter;
use super::scale::PxPerPt;
use crate::button::ButtonState;
use crate::navigation::{HeaderLayout, NavigationError};
use crate::tokens::UiKitTokens;

pub fn navigation_header_items(
    layout: &HeaderLayout,
    back: ButtonState,
    tokens: &UiKitTokens,
    scale: PxPerPt,
) -> Result<Vec<DrawItem>, NavigationError> {
    let paint = PagePainter { scale };
    let accent = tokens.colors.focus_yellow;
    let back_opacity = match back {
        ButtonState::Normal => Opacity::OPAQUE,
        ButtonState::Pressed => Opacity::new(tokens.navigation.back_pressed_opacity).map_err(|_| {
            NavigationError::Tokens(crate::tokens::TokenError::OutOfRange {
                name: "navigation.back_pressed_opacity",
                value: f64::from(tokens.navigation.back_pressed_opacity),
            })
        })?,
    };
    let mut items = vec![paint.icon(IconId::ChevronLeft, layout.back_icon, accent, back_opacity)];
    items.extend(paint.text(&layout.back_label, accent, back_opacity));
    items.extend(paint.text(&layout.title, tokens.colors.text_primary, Opacity::OPAQUE));
    Ok(items)
}
