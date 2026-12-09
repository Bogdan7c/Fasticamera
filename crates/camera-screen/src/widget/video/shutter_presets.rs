//! Ряд из 4 быстрых чипов выдержки под текущий FPS внутри карточки `Выдержка + ISO` (`A3`).
//!
//! Показывается только в режиме `VIDEO` (или во время активной записи); в `PHOTO` скрыт и касаний не ловит.

use ui_core::geometry::Rect;
use ui_core::gesture::GestureEvent;
use ui_core::id::NodeId;
use ui_draw::color::Opacity;
use ui_draw::draw_list::{DrawItem, ShapeItem};
use ui_draw::geometry::PxSize;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::centered_text;

use super::super::button::{ButtonEvent, PressButton};
use super::super::error::WidgetError;
use super::super::intent::{ButtonId, ScreenGesture};
use super::super::kit::SceneKit;
use super::super::layers::{DrawLayers, Layer, VisualIndex};
use super::super::manual_exposure_geometry::ManualExposureCardVariant;
use super::super::text_runs::TextRuns;
use super::super::{Ctx, Outputs};
use crate::action::ScreenAction;
use crate::video::presets::{ShutterPreset, matches_preset, shutter_presets_for_fps};

const CHIP_COUNT: usize = 4;

pub(crate) struct ShutterPresetsRow {
    chips: [PressButton; CHIP_COUNT],
    presets: [ShutterPreset; CHIP_COUNT],
    shown: bool,
}

impl ShutterPresetsRow {
    pub(crate) fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        (card_node, card_rect): (NodeId, Rect),
    ) -> Result<Self, WidgetError> {
        let g = ctx.geometry;
        let variant = ManualExposureCardVariant::VideoWithPresets;
        let presets = shutter_presets_for_fps(ctx.state.effective_video_fps());
        let mut make = |index: usize| -> Result<PressButton, WidgetError> {
            let rect = g.manual_exposure_shutter_preset_chip(variant, index);
            let node = kit.add_node(card_node, "manual_shutter_preset", rect, card_rect)?;
            let button = PressButton::attach(kit, ButtonId::ManualShutterPreset(index as u8), node, rect, ctx)?;
            kit.set_shown(node, false)?;
            Ok(button)
        };
        Ok(Self {
            chips: [make(0)?, make(1)?, make(2)?, make(3)?],
            presets,
            shown: false,
        })
    }

    pub(crate) fn sync(
        &mut self,
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        (card_rect, open, visible): (Rect, bool, bool),
    ) -> Result<(), WidgetError> {
        self.presets = shutter_presets_for_fps(ctx.state.effective_video_fps());
        let should_show = open && visible;
        for (index, chip) in self.chips.iter_mut().enumerate() {
            if visible {
                let frame = ctx
                    .geometry
                    .manual_exposure_shutter_preset_chip(ManualExposureCardVariant::VideoWithPresets, index);
                kit.move_node(chip.node(), frame, card_rect)?;
                chip.set_frame(frame)?;
            }
            if should_show != self.shown {
                kit.set_shown(chip.node(), should_show)?;
            }
            kit.set_interactive(chip.node(), should_show)?;
        }
        self.shown = should_show;
        Ok(())
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        let ScreenGesture::Press(ButtonId::ManualShutterPreset(index)) = event.intent else {
            return Ok(false);
        };
        let Some(chip) = self.chips.get_mut(usize::from(index)) else {
            return Ok(false);
        };
        if chip.handle(event.state, event.data, event.time)? == ButtonEvent::Activated
            && let Some(preset) = self.presets.get(usize::from(index)).copied()
        {
            out.actions.push(ScreenAction::ManualShutterPresetSelected(preset));
        }
        Ok(true)
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
        (opacity, slide_px, visible): (Opacity, f32, bool),
    ) -> Result<(), WidgetError> {
        if !visible || opacity.get() <= 0.0 {
            return Ok(());
        }
        let presets = shutter_presets_for_fps(ctx.state.effective_video_fps());
        let displayed_shutter = ctx.state.camera_facts().manual_exposure.displayed_shutter();
        let is_manual_shutter = !ctx.state.camera_facts().manual_exposure.shutter_control.is_auto();
        let layout = &ctx.geometry.config().video;
        let colors = &ctx.tokens.colors;
        let chip_size = PxSize::new(
            ctx.px.px(layout.manual_presets_chip_width_pt),
            ctx.px.px(layout.manual_presets_chip_height_pt),
        );
        let corner = CornerSpec::circular(ctx.px.px(layout.manual_presets_chip_height_pt * 0.5));
        let slide = Affine2::translate(0.0, slide_px);

        for (index, chip) in self.chips.iter().enumerate() {
            let Some(placement) = visuals.placement(chip.node()) else {
                continue;
            };
            let preset = presets[index];
            let selected =
                is_manual_shutter && displayed_shutter.is_some_and(|exposure| matches_preset(exposure, preset));
            let fill = if selected {
                colors.focus_yellow
            } else {
                colors.text_primary.with_alpha(0.16)
            };
            let text_color = if selected {
                colors.plate_text
            } else {
                colors.text_primary
            };
            let host = placement.transform.then(slide);
            layers.push(
                Layer::Content,
                DrawItem::Shape(ShapeItem {
                    geometry: ShapeGeometry::RoundedRect {
                        size: chip_size,
                        corner,
                    },
                    transform: host,
                    fill,
                    stroke: None,
                    shadow: None,
                    opacity,
                }),
            );
            let run = texts.run(ctx, preset.label, TextRoleKind::Caption)?;
            layers.push(Layer::Content, centered_text(run, host, text_color, opacity));
        }
        Ok(())
    }
}
