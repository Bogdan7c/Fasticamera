//! Горизонтальная дорожка замка QuickTake справа от затвора во время удержания (`A4`).

use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::{DrawItem, ShapeItem, StrokeStyle};
use ui_draw::geometry::PxSize;
use ui_draw::icons::IconId;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;
use ui_kit::view::centered_icon;

use super::super::Ctx;
use super::super::error::WidgetError;
use super::super::kit::SceneKit;
use super::super::layers::{DrawLayers, Layer};
use super::super::tool_card_content::open_card_tool;
use crate::state::ShutterVisibility;
use crate::video::QuickTakePhase;

#[derive(Debug, Default)]
pub(crate) struct QuickTakeTrackWidget {
    vertical_offset_pt: f64,
}

impl QuickTakeTrackWidget {
    pub(crate) fn sync(&mut self, _kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        self.vertical_offset_pt = match ctx.state.shutter_visibility() {
            ShutterVisibility::RaisedAboveCard => -ctx
                .geometry
                .raised_shutter_offset_for_state(ctx.state, open_card_tool(ctx.state)),
            _ => 0.0,
        };
        Ok(())
    }

    pub(crate) fn draw(&self, ctx: &Ctx<'_>, layers: &mut DrawLayers) -> Result<(), WidgetError> {
        let QuickTakePhase::HoldingTouch { drag_x_pt, .. } = ctx.state.video().quicktake() else {
            return Ok(());
        };
        let video = &ctx.geometry.config().video;
        let bottom = &ctx.geometry.config().bottom;
        let rect = video.quicktake_track_rect(bottom, ctx.geometry.bottom_shift_pt());
        let cy = rect.center().y + self.vertical_offset_pt;
        let host = Affine2::translate(ctx.px.px(rect.center().x), ctx.px.px(cy));
        let colors = &ctx.tokens.colors;

        // Капсула дорожки с тонким светлым ободком.
        layers.push(
            Layer::Plain,
            DrawItem::Shape(ShapeItem {
                geometry: ShapeGeometry::RoundedRect {
                    size: PxSize::new(ctx.px.px(rect.size.width), ctx.px.px(rect.size.height)),
                    corner: CornerSpec::circular(ctx.px.px(rect.size.height * 0.5)),
                },
                transform: host,
                fill: DisplayColor::rgb(28.0 / 255.0, 28.0 / 255.0, 28.0 / 255.0),
                stroke: Some(StrokeStyle {
                    width_px: ctx.px.px(1.5),
                    color: colors.text_primary.with_alpha(0.35),
                }),
                shadow: None,
                opacity: Opacity::OPAQUE,
            }),
        );

        // Иконка замка на правом конце дорожки (подсвечивается жёлтым в зоне захвата).
        let threshold = video.quicktake_lock_threshold_pt();
        let near_lock = drag_x_pt >= threshold * 0.8;
        let lock_x = bottom.shutter_center_x_pt + video.quicktake_track_length_pt;
        let lock_host = Affine2::translate(ctx.px.px(lock_x), ctx.px.px(cy));
        let lock_color = if near_lock {
            colors.focus_yellow
        } else {
            colors.text_primary
        };
        layers.push(
            Layer::Content,
            centered_icon(
                IconId::Lock,
                video.side_icon_size_pt,
                ctx.px,
                lock_host,
                lock_color,
                Opacity::OPAQUE,
            ),
        );

        // Индикатор положения пальца вдоль дорожки замка.
        let clamped_dx = drag_x_pt.clamp(0.0, video.quicktake_track_length_pt);
        let knob_host = Affine2::translate(ctx.px.px(bottom.shutter_center_x_pt + clamped_dx), ctx.px.px(cy));
        layers.push(
            Layer::Content,
            DrawItem::Shape(ShapeItem {
                geometry: ShapeGeometry::Circle {
                    diameter: ctx.px.px(14.0),
                },
                transform: knob_host,
                fill: colors.record_red,
                stroke: None,
                shadow: None,
                opacity: Opacity::OPAQUE,
            }),
        );
        Ok(())
    }
}
