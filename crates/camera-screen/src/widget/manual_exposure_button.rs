//! Быстрая капля выдержки рядом с затвором в `PHOTO` (сессия 08e).
//!
//! Зеркалит [`super::white_button::WhiteButtonWidget`]:
//! * всегда занимает сторону затвора, противоположную `WhiteButtonSide`;
//! * поднимается и скрывается синхронно с затвором через [`ShutterRowPose`];
//! * показывает две строки: сверху текущую выдержку (`1/1000`, `1/60`, `1/20`, `0.5s`, `1s`),
//!   снизу режим (`AUTO`, `S`, `ISO`, `M`);
//! * белая на полном `AUTO`, жёлтая при ручной выдержке, ISO или обоих;
//! * тап открывает/закрывает карточку «Выдержка + ISO», долгое нажатие сбрасывает обе оси в `AUTO`.

use ui_core::geometry::Rect;
use ui_core::gesture::{GestureData, GestureEvent, GestureState, LongPressSpec, RecognizerSpec};
use ui_core::id::NodeId;
use ui_draw::color::Opacity;
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::{GlassShape, centered_text, opacity_of_placement};

use super::button::{ButtonEvent, PressButton};
use super::error::WidgetError;
use super::intent::{ButtonId, ScreenGesture};
use super::kit::SceneKit;
use super::layers::{DrawLayers, Layer, VisualIndex};
use super::shutter_row::ShutterRowPose;
use super::text_runs::TextRuns;
use super::white_button::fit_scale;
use super::{Ctx, Outputs, PHOTO_SURFACE_MATERIAL, rotation_only, single_member_material};
use crate::action::ScreenAction;
use crate::manual_exposure_display::format_shutter_or_missing;
use crate::white_config::WhiteButtonSide;

/// Капля выдержки у затвора в `PHOTO`.
pub(crate) struct ManualExposureButtonWidget {
    button: PressButton,
    content: NodeId,
    pose: ShutterRowPose,
    base_frame: Rect,
    /// Сторона кнопки белого, от которой отложена противоположная позиция этой капли.
    laid_out_white_side: WhiteButtonSide,
}

impl ManualExposureButtonWidget {
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        let white_side = ctx.state.settings_view().white_button_side();
        let frame = ctx.geometry.manual_exposure_button(white_side);
        let node = kit.add_node(parent, "manual_exposure_button", frame, ctx.geometry.screen())?;
        let button = PressButton::attach(kit, ButtonId::ManualExposureButton, node, frame, ctx)?;
        kit.add_recognizer(
            node,
            RecognizerSpec::LongPress(LongPressSpec::default()),
            ScreenGesture::ManualExposureButtonLongPress,
        )?;
        let content = kit.add_rotating_content(node, "manual_exposure_button_content")?;
        Ok(Self {
            button,
            content,
            pose: ShutterRowPose::default(),
            base_frame: frame,
            laid_out_white_side: white_side,
        })
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        match event.intent {
            ScreenGesture::Press(ButtonId::ManualExposureButton) => {
                if self.button.handle(event.state, event.data, event.time)? == ButtonEvent::Activated {
                    out.actions.push(ScreenAction::ManualExposureButtonTapped);
                }
                Ok(true)
            }
            ScreenGesture::ManualExposureButtonLongPress => {
                if event.state == GestureState::Began && matches!(event.data, GestureData::LongPress { .. }) {
                    out.actions.push(ScreenAction::ManualExposureButtonLongPressed);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Синхронизирует сторону (зеркально кнопке белого) и общую позу ряда затвора.
    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        self.follow_white_side(kit, ctx)?;
        let offset_pt = self.pose.sync(kit, ctx, self.button.node())?;
        self.button.set_frame(Rect::from_xywh(
            self.base_frame.min_x(),
            self.base_frame.min_y() + offset_pt,
            self.base_frame.size.width,
            self.base_frame.size.height,
        ))
    }

    fn follow_white_side(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let white_side = ctx.state.settings_view().white_button_side();
        if white_side == self.laid_out_white_side {
            return Ok(());
        }
        let frame = ctx.geometry.manual_exposure_button(white_side);
        kit.move_node(self.button.node(), frame, ctx.geometry.screen())?;
        self.base_frame = frame;
        self.laid_out_white_side = white_side;
        Ok(())
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let Some(placement) = visuals.placement(self.button.node()) else {
            return Ok(());
        };
        if placement.opacity <= 0.0 {
            return Ok(());
        }
        let (backing, host) = single_member_material(
            ctx,
            PHOTO_SURFACE_MATERIAL,
            GlassShape::Circle,
            &placement,
            self.button.press_state(ctx.now),
            "manual_exposure_button",
        )?;
        layers.push(Layer::Glass, backing);
        let Some(content_placement) = visuals.placement(self.content) else {
            return Ok(());
        };
        let host = rotation_only(&content_placement, &placement, host);
        self.draw_labels(
            ctx,
            host,
            opacity_of_placement(&content_placement, "manual_exposure_button_content")?,
            layers,
            texts,
        )
    }

    fn draw_labels(
        &self,
        ctx: &Ctx<'_>,
        host: Affine2,
        opacity: Opacity,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let strip = &ctx.geometry.config().strip;
        let facts = ctx.state.camera_facts().manual_exposure;
        let mode = facts.mode();
        let color = if mode.is_manual_any() {
            ctx.tokens.colors.focus_yellow
        } else {
            ctx.tokens.colors.text_primary
        };
        let max_width_px = ctx.px.px(ctx.geometry.config().white_button.number_max_width_pt);
        let line_at = |offset_pt: f64| Affine2::translate(0.0, ctx.px.px(offset_pt)).then(host);

        let shutter_text = format_shutter_or_missing(facts.displayed_shutter());
        let value = texts.run(ctx, &shutter_text, TextRoleKind::StripValue)?;
        let fit = fit_scale(value.advance_px, max_width_px);
        layers.push(
            Layer::Content,
            centered_text(
                value,
                Affine2::uniform_scale(fit).then(line_at(strip.ev_value_offset_pt)),
                color,
                opacity,
            ),
        );

        let unit = texts.run(ctx, mode.short_label(), TextRoleKind::StripUnit)?;
        let unit_fit = fit_scale(unit.advance_px, max_width_px);
        layers.push(
            Layer::Content,
            centered_text(
                unit,
                Affine2::uniform_scale(unit_fit).then(line_at(strip.ev_unit_offset_pt)),
                color,
                opacity,
            ),
        );
        Ok(())
    }
}
