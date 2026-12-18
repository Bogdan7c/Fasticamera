//! Значок «Debug» над кадром (план `flight-recorder`, FR18, FR70): виден, пока включён журнал «чёрного ящика» ИЛИ
//! запись RAW-сцены.
//!
//! Виджет без состояния и без касаний: каждый кадр спрашивает снимок настроек (`SettingsView::debug_badge_is_wanted`),
//! экран значения не хранит (правило 14b). Пилюля стоит по центру верхней служебной зоны, сразу под безопасной зоной
//! сверху; цвета и шрифт — токены `ui-kit` (как у плашек экрана), числа и подпись — в `DebugBadgeLayout`.

use ui_core::geometry::{Point, Rect, Size};
use ui_draw::color::Opacity;
use ui_draw::draw_list::{DrawItem, ShapeItem};
use ui_draw::geometry::PxSize;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::centered_text;

use super::Ctx;
use super::error::WidgetError;
use super::layers::{DrawLayers, Layer};
use super::text_runs::TextRuns;

/// Рамка пилюли в pt: по центру экрана, верх — под безопасной зоной сверху плюс отступ из конфига.
pub(crate) fn badge_rect(ctx: &Ctx<'_>, text_width_pt: f64) -> Rect {
    let layout = &ctx.config.widgets.debug_badge;
    let screen = ctx.geometry.screen();
    let width = text_width_pt + 2.0 * layout.horizontal_padding_pt;
    let top = ctx.geometry.safe_top_pt(ctx.state.safe_area()) + layout.top_margin_pt;
    Rect::centered_at(
        Point::new(screen.center().x, top + layout.height_pt * 0.5),
        Size::new(width, layout.height_pt),
    )
}

pub(crate) struct DebugBadgeWidget;

impl DebugBadgeWidget {
    /// Рисует пилюлю, если включён журнал или запись сцены; иначе не делает ничего.
    pub(crate) fn draw(ctx: &Ctx<'_>, layers: &mut DrawLayers, texts: &mut TextRuns) -> Result<(), WidgetError> {
        if !ctx.state.settings_view().debug_badge_is_wanted() {
            return Ok(());
        }
        let colors = &ctx.tokens.colors;
        let run = texts.run(ctx, &ctx.config.widgets.debug_badge.text, TextRoleKind::Caption)?;
        let rect = badge_rect(ctx, f64::from(run.advance_px / ctx.px.get()));
        let host = Affine2::translate(ctx.px.px(rect.center().x), ctx.px.px(rect.center().y));
        layers.push(
            Layer::Plain,
            DrawItem::Shape(ShapeItem {
                geometry: ShapeGeometry::RoundedRect {
                    size: PxSize::new(ctx.px.px(rect.size.width), ctx.px.px(rect.size.height)),
                    corner: CornerSpec::circular(ctx.px.px(rect.size.height * 0.5)),
                },
                transform: host,
                fill: colors.focus_yellow,
                stroke: None,
                shadow: None,
                opacity: Opacity::OPAQUE,
            }),
        );
        layers.push(
            Layer::Content,
            centered_text(run, host, colors.plate_text, Opacity::OPAQUE),
        );
        Ok(())
    }
}
