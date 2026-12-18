//! Боковые кнопки во время активной видеозаписи (`Pause / Resume` слева и `Photo` справа, `A4`, `VD9`).
//!
//! Оба узла используют [`ShutterRowPose`], поэтому при открытии карточки `Выдержка + ISO` или `White` все 5
//! элементов линии затвора поднимаются вверх как одно целое.

use ui_core::geometry::Rect;
use ui_core::gesture::GestureEvent;
use ui_core::id::NodeId;
use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::{DrawItem, ShapeItem, StrokeStyle};
use ui_draw::icons::IconId;
use ui_draw::shape::ShapeGeometry;
use ui_draw::transform::Affine2;
use ui_kit::view::{GlassShape, centered_icon};

use super::super::button::{ButtonEvent, PressButton};
use super::super::error::WidgetError;
use super::super::intent::{ButtonId, ScreenGesture};
use super::super::kit::SceneKit;
use super::super::layers::{DrawLayers, Layer, VisualIndex};
use super::super::shutter_row::ShutterRowPose;
use super::super::{Ctx, Outputs, PHOTO_SURFACE_MATERIAL, rotation_only, single_member_material};
use crate::action::ScreenAction;
use crate::shutter::ShutterState;
use crate::state::ShutterVisibility;

pub(crate) struct VideoRecordingControlsWidget {
    pause_button: PressButton,
    pause_icon: NodeId,
    pause_pose: ShutterRowPose,
    pause_base_frame: Rect,

    photo_button: PressButton,
    photo_pose: ShutterRowPose,
    photo_base_frame: Rect,
}

impl VideoRecordingControlsWidget {
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        let bottom = &ctx.geometry.config().bottom;
        let shift = ctx.geometry.bottom_shift_pt();
        let video = &ctx.geometry.config().video;

        let pause_frame = video.pause_button_rect(bottom, shift);
        let pause_node = kit.add_node(parent, "video_pause_button", pause_frame, ctx.geometry.screen())?;
        let pause_button = PressButton::attach(kit, ButtonId::VideoPauseResume, pause_node, pause_frame, ctx)?;
        let pause_icon = kit.add_rotating_content(pause_node, "video_pause_icon")?;
        kit.set_shown(pause_node, false)?;

        let photo_frame = video.photo_button_rect(bottom, shift);
        let photo_node = kit.add_node(parent, "video_photo_button", photo_frame, ctx.geometry.screen())?;
        let photo_button = PressButton::attach(kit, ButtonId::VideoStillShutter, photo_node, photo_frame, ctx)?;
        kit.set_shown(photo_node, false)?;

        Ok(Self {
            pause_button,
            pause_icon,
            pause_pose: ShutterRowPose::default(),
            pause_base_frame: pause_frame,
            photo_button,
            photo_pose: ShutterRowPose::default(),
            photo_base_frame: photo_frame,
        })
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        match event.intent {
            ScreenGesture::Press(ButtonId::VideoPauseResume) => {
                if self.pause_button.handle(event.state, event.data, event.time)? == ButtonEvent::Activated {
                    out.actions
                        .push(ScreenAction::VideoPauseResumeTapped { at: event.time });
                }
                Ok(true)
            }
            ScreenGesture::Press(ButtonId::VideoStillShutter) => {
                if self.photo_button.handle(event.state, event.data, event.time)? == ButtonEvent::Activated {
                    out.actions
                        .push(ScreenAction::VideoStillShutterTapped { at: event.time });
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let visible = ctx.state.shutter().is_video_active() && !ctx.state.video().quicktake().shows_lock_track();
        // Во время RAW-сцены нет ни кнопки снимка (FR90: снимок нагрузил бы процессор и накопитель и мог бы оборвать
        // сцену), ни кнопки паузы (FR92: на паузе обработка идёт на кадрах, которые в сцену не пишутся, и память
        // алгоритмов телефона разошлась бы с ПК).
        let scene_controls_visible = visible && !ctx.state.raw_scene_in_progress();
        let photo_visible = scene_controls_visible;
        let pause_visible = scene_controls_visible;
        let pause_offset = self.pause_pose.sync(kit, ctx, self.pause_button.node())?;
        let photo_offset = self.photo_pose.sync(kit, ctx, self.photo_button.node())?;

        kit.set_shown(self.pause_button.node(), pause_visible)?;
        kit.set_shown(self.photo_button.node(), photo_visible)?;

        let drawer_free = ctx.state.shutter_visibility() != ShutterVisibility::HiddenUnderDrawer;
        kit.set_interactive(self.pause_button.node(), pause_visible && drawer_free)?;
        kit.set_interactive(self.photo_button.node(), photo_visible && drawer_free)?;

        self.pause_button.set_frame(Rect::from_xywh(
            self.pause_base_frame.min_x(),
            self.pause_base_frame.min_y() + pause_offset,
            self.pause_base_frame.size.width,
            self.pause_base_frame.size.height,
        ))?;
        self.photo_button.set_frame(Rect::from_xywh(
            self.photo_base_frame.min_x(),
            self.photo_base_frame.min_y() + photo_offset,
            self.photo_base_frame.size.width,
            self.photo_base_frame.size.height,
        ))?;
        Ok(())
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
    ) -> Result<(), WidgetError> {
        if !ctx.state.shutter().is_video_active() || ctx.state.video().quicktake().shows_lock_track() {
            return Ok(());
        }
        let video = &ctx.geometry.config().video;
        let colors = &ctx.tokens.colors;

        if let (Some(button), Some(content)) = (
            visuals.placement(self.pause_button.node()),
            visuals.placement(self.pause_icon),
        ) && button.opacity > 0.0
            && !ctx.state.raw_scene_in_progress()
        {
            let (surface, member_host) = single_member_material(
                ctx,
                PHOTO_SURFACE_MATERIAL,
                GlassShape::Circle,
                &button,
                self.pause_button.press_state(ctx.now),
                "video_pause_button",
            )?;
            layers.push(Layer::Glass, surface);
            let icon = if matches!(ctx.state.shutter(), ShutterState::Paused { .. }) {
                IconId::Play
            } else {
                IconId::Pause
            };
            let host = rotation_only(&content, &button, member_host);
            layers.push(
                Layer::Content,
                centered_icon(
                    icon,
                    video.side_icon_size_pt,
                    ctx.px,
                    host,
                    colors.text_primary,
                    Opacity::OPAQUE,
                ),
            );
        }

        if let Some(button) = visuals.placement(self.photo_button.node())
            && button.opacity > 0.0
            && !ctx.state.raw_scene_in_progress()
        {
            let press = self.photo_button.press_state(ctx.now);
            let scale = 1.0 - 0.08 * press.amount.clamp(0.0, 1.0);
            let host = Affine2::uniform_scale(scale).then(button.transform);
            let outer_diameter = ctx.px.px(video.side_button_diameter_pt);
            layers.push(
                Layer::Plain,
                DrawItem::Shape(ShapeItem {
                    geometry: ShapeGeometry::Circle {
                        diameter: outer_diameter,
                    },
                    transform: button.transform,
                    fill: DisplayColor::rgb(28.0 / 255.0, 28.0 / 255.0, 28.0 / 255.0),
                    stroke: Some(StrokeStyle {
                        width_px: ctx.px.px(2.0),
                        color: colors.text_primary.with_alpha(0.55),
                    }),
                    shadow: None,
                    opacity: Opacity::OPAQUE,
                }),
            );
            let disc_diameter = ctx.px.px(video.photo_inner_disc_diameter_pt);
            layers.push(
                Layer::Content,
                DrawItem::Shape(ShapeItem {
                    geometry: ShapeGeometry::Circle {
                        diameter: disc_diameter,
                    },
                    transform: host,
                    fill: colors.text_primary,
                    stroke: None,
                    shadow: None,
                    opacity: Opacity::OPAQUE,
                }),
            );
        }
        Ok(())
    }
}
