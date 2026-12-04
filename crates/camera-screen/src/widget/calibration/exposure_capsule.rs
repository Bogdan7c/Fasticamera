//! Капсула ручной выдержки и ISO в нижнем ряду раздела калибровки (сессия 08e).
//!
//! Стоит в просвете между укороченной справа капсулой режимов и кнопкой меню `( ⋯ )`. Показывает текущую
//! выдержку (и режим `AUTO / S / ISO / M`), белая на полном `AUTO` и жёлтая при ручной настройке.
//! Тап открывает/закрывает карточку «Выдержка + ISO» (`SectionCard::ManualExposure`) на материале раздела,
//! долгое нажатие мгновенно сбрасывает обе оси в `AUTO`.

use ui_core::geometry::{Rect, Size};
use ui_core::gesture::{GestureData, GestureEvent, GestureState, LongPressSpec, RecognizerSpec};
use ui_core::id::NodeId;
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::{GlassShape, centered_text};

use super::paint::NodePaint;
use crate::action::ScreenAction;
use crate::manual_exposure_display::format_shutter_or_missing;
use crate::widget::button::{ButtonEvent, PressButton};
use crate::widget::error::WidgetError;
use crate::widget::intent::{ButtonId, ScreenGesture};
use crate::widget::kit::SceneKit;
use crate::widget::layers::{DrawLayers, Layer, VisualIndex};
use crate::widget::text_runs::TextRuns;
use crate::widget::white_button::fit_scale;
use crate::widget::{Ctx, Outputs, SECTION_PANEL_MATERIAL, single_member_material};

/// Капсула ручной выдержки и ISO в нижнем ряду `CALIBRATE`.
pub(super) struct ExposureCapsule {
    button: PressButton,
    /// Видимый размер стеклянной капсулы (зона касания по высоте расширяется до `button_touch_side_pt`).
    size: Size,
}

impl ExposureCapsule {
    /// Строит капсулу в рамке `slot` (система корня раздела).
    pub(super) fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        (parent, parent_rect): (NodeId, Rect),
        slot: Rect,
    ) -> Result<Self, WidgetError> {
        let node = kit.add_node(parent, "calib_exposure_capsule", slot, parent_rect)?;
        let button = PressButton::attach(kit, ButtonId::SectionManualExposureCapsule, node, slot, ctx)?;
        kit.add_recognizer(
            node,
            RecognizerSpec::LongPress(LongPressSpec::default()),
            ScreenGesture::SectionManualExposureCapsuleLongPress,
        )?;
        kit.ensure_min_touch_side(node, slot, ctx.geometry.config().card.button_touch_side_pt)?;
        Ok(Self {
            button,
            size: slot.size,
        })
    }

    /// Тап открывает карточку выдержки/ISO, долгое нажатие сбрасывает обе оси в `AUTO`.
    pub(super) fn handle_gesture(
        &mut self,
        kit: &SceneKit,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        match event.intent {
            ScreenGesture::Press(ButtonId::SectionManualExposureCapsule) => {
                let data = kit.gesture_data_in_node(self.button.node(), event.data);
                if self.button.handle(event.state, data, event.time)? == ButtonEvent::Activated {
                    out.actions.push(ScreenAction::ManualExposureButtonTapped);
                }
                Ok(true)
            }
            ScreenGesture::SectionManualExposureCapsuleLongPress => {
                if event.state == GestureState::Began && matches!(event.data, GestureData::LongPress { .. }) {
                    out.actions.push(ScreenAction::ManualExposureButtonLongPressed);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let Some(placement) = visuals.placement(self.button.node()) else {
            return Ok(());
        };
        let (surface, _host) = single_member_material(
            ctx,
            SECTION_PANEL_MATERIAL,
            GlassShape::Capsule,
            &placement,
            self.button.press_state(ctx.now),
            "calib_exposure_capsule",
        )?;
        layers.push(Layer::Glass, surface);
        let Some(paint) = NodePaint::new(ctx, placement, 1.0)? else {
            return Ok(());
        };
        let facts = ctx.state.camera_facts().manual_exposure;
        let mode = facts.mode();
        let color = if mode.is_manual_any() {
            ctx.tokens.colors.focus_yellow
        } else {
            ctx.tokens.colors.text_primary
        };
        let strip = &ctx.geometry.config().strip;
        let widgets = &ctx.config.calibration.widgets;
        let room_px = ctx
            .px
            .px((self.size.width - 2.0 * widgets.scope_white_capsule_padding_pt).max(1.0));
        let line_at = |offset_pt: f64| paint.at(0.0, offset_pt);

        let shutter_text = format_shutter_or_missing(facts.displayed_shutter());
        let value_run = texts.run(ctx, &shutter_text, TextRoleKind::StripValue)?;
        let value_fit = fit_scale(value_run.advance_px, room_px);
        layers.push(
            Layer::Content,
            centered_text(
                value_run,
                Affine2::uniform_scale(value_fit).then(line_at(strip.ev_value_offset_pt)),
                color,
                paint.opacity(),
            ),
        );

        let mode_run = texts.run(ctx, mode.short_label(), TextRoleKind::StripUnit)?;
        let mode_fit = fit_scale(mode_run.advance_px, room_px);
        layers.push(
            Layer::Content,
            centered_text(
                mode_run,
                Affine2::uniform_scale(mode_fit).then(line_at(strip.ev_unit_offset_pt)),
                color,
                paint.opacity(),
            ),
        );
        Ok(())
    }
}
