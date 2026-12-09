//! Неблокирующий слот индикаторов видео-помощников (`VA6`: MF, Zebra, Peaking).
//!
//! Работает независимо от `View Assist` и профиля `ACEScct LOG`: индикаторы остаются видимыми
//! всегда, когда включён хотя бы один флаг [`video_contract::VideoAssistantFlags`].

use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::{DrawItem, ShapeItem};
use ui_draw::geometry::PxSize;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::centered_text;
use video_contract::AssistantOverlayToggle;

use super::super::Ctx;
use super::super::error::WidgetError;
use super::super::layers::{DrawLayers, Layer};
use super::super::text_runs::TextRuns;
use crate::mode_behaviour::ShutterRole;

pub(crate) struct AssistantOverlaySlot;

impl AssistantOverlaySlot {
    pub(crate) fn draw(ctx: &Ctx<'_>, layers: &mut DrawLayers, texts: &mut TextRuns) -> Result<(), WidgetError> {
        let is_video_active =
            ctx.state.mode_behaviour().shutter_role == ShutterRole::Video || ctx.state.shutter().is_video_active();
        if !is_video_active {
            return Ok(());
        }
        let flags = ctx.state.video().assistant_overlays();
        let mut tags = Vec::with_capacity(3);
        if flags.manual_focus_overlay == AssistantOverlayToggle::On {
            tags.push("MF".to_owned());
        }
        if let Some(ire) = flags.zebra_ire {
            tags.push(format!("ZEBRA {}", ire.value()));
        }
        if flags.focus_peaking == AssistantOverlayToggle::On {
            tags.push("PEAK".to_owned());
        }
        if tags.is_empty() {
            return Ok(());
        }
        let Some(frame) = ctx.state.frame_rect_in_surface() else {
            return Ok(());
        };
        let label = tags.join(" · ");
        let run = texts.run(ctx, &label, TextRoleKind::Caption)?;
        let width_px = run.advance_px + ctx.px.px(16.0);
        let height_px = ctx.px.px(22.0);
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());
        let top_bar_bottom = ctx.geometry.config().video.top_bar_center_y(shift, safe_top)
            + ctx.geometry.config().video.format_pill_touch_height_pt * 0.5;
        let x = frame.min_x() + 12.0;
        let y = (frame.min_y() + 20.0).max(top_bar_bottom + 32.0);
        let host = Affine2::translate(ctx.px.px(x) + width_px * 0.5, ctx.px.px(y));
        let colors = &ctx.tokens.colors;
        layers.push(
            Layer::Plain,
            DrawItem::Shape(ShapeItem {
                geometry: ShapeGeometry::RoundedRect {
                    size: PxSize::new(width_px, height_px),
                    corner: CornerSpec::circular(height_px * 0.5),
                },
                transform: host,
                fill: DisplayColor::rgb(28.0 / 255.0, 28.0 / 255.0, 28.0 / 255.0).with_alpha(0.85),
                stroke: None,
                shadow: None,
                opacity: Opacity::OPAQUE,
            }),
        );
        layers.push(
            Layer::Content,
            centered_text(run, host, colors.focus_yellow, Opacity::OPAQUE),
        );
        Ok(())
    }
}
