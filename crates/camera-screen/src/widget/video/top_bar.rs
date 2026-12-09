//! Верхняя панель режима `VIDEO` и активной записи (`A1`, `A2`, `VD3`, `VD15`, `14k`).
//!
//! * В покое (`Idle`): слева плашка формата (`4K · 60` + `HDR`/`LOG` + `VA`), рядом плашка остатка
//!   места / USB (`42m`, `USB · 1h 20m`, красный `USB OFF`), справа значки статуса (`Torch`, `Dual-Cam`, `EV`).
//! * Во время записи/паузы/замка QuickTake: по центру красная капсула таймера `00:00:00` и рядом
//!   плашка остатка памяти (жёлтая при `LowWarning`, красная при `BelowHardStop`/`USB OFF`).
//! * Все координаты прижимаются не выше `safe_top_pt + safe_top_margin_pt` (`14k`).

use ui_core::geometry::Rect;
use ui_core::gesture::GestureEvent;
use ui_core::id::NodeId;
use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::{DrawItem, ShapeItem};
use ui_draw::geometry::PxSize;
use ui_draw::icons::IconId;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::{GlassShape, centered_icon, centered_text};

use super::super::button::{ButtonEvent, PressButton};
use super::super::error::WidgetError;
use super::super::exposure_link::format_ev;
use super::super::intent::{ButtonId, ScreenGesture};
use super::super::kit::SceneKit;
use super::super::layers::{DrawLayers, Layer, VisualIndex};
use super::super::text_runs::TextRuns;
use super::super::tool_card_content::torch_icon;
use super::super::{Ctx, Outputs, PHOTO_SURFACE_MATERIAL, rotation_only, single_member_material};
use crate::action::ScreenAction;
use crate::facts::FlashAvailability;
use crate::mode_behaviour::ShutterRole;
use crate::shutter::ShutterState;
use crate::state::PanelState;
use crate::tools::ToolId;
use crate::video::display::format_recording_timer;
use crate::video::facts::StorageBadge;

const MAX_RIGHT_BADGES: usize = 3;

struct StatusBadgeSlot {
    button: PressButton,
    content: NodeId,
    tool: Option<ToolId>,
}

pub(crate) struct VideoTopBarWidget {
    format_pill: PressButton,
    format_pill_placed: Option<Rect>,
    badges: Vec<StatusBadgeSlot>,
    badges_placed: Vec<Option<Rect>>,
}

impl VideoTopBarWidget {
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        let video_layout = &ctx.geometry.config().video;
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());
        let pill_rect = video_layout.format_pill_touch_rect(shift, safe_top);
        let pill_node = kit.add_node(parent, "video_format_pill", pill_rect, ctx.geometry.screen())?;
        let format_pill = PressButton::attach(kit, ButtonId::VideoFormatPill, pill_node, pill_rect, ctx)?;
        kit.set_shown(pill_node, false)?;

        let screen_width = ctx.geometry.screen().size.width;
        let mut badges = Vec::with_capacity(MAX_RIGHT_BADGES);
        let mut badges_placed = Vec::with_capacity(MAX_RIGHT_BADGES);
        for slot in 0..MAX_RIGHT_BADGES {
            let rect = video_layout.right_status_badge_rect(screen_width, shift, safe_top, slot);
            let node = kit.add_node(parent, "video_status_badge", rect, ctx.geometry.screen())?;
            let button = PressButton::attach(kit, ButtonId::VideoStatusBadge(slot as u8), node, rect, ctx)?;
            let content = kit.add_rotating_content(node, "video_status_badge_icon")?;
            kit.set_shown(node, false)?;
            badges.push(StatusBadgeSlot {
                button,
                content,
                tool: None,
            });
            badges_placed.push(Some(rect));
        }

        Ok(Self {
            format_pill,
            format_pill_placed: Some(pill_rect),
            badges,
            badges_placed,
        })
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        match event.intent {
            ScreenGesture::Press(ButtonId::VideoFormatPill) => {
                if self.format_pill.handle(event.state, event.data, event.time)? == ButtonEvent::Activated {
                    out.actions.push(ScreenAction::VideoFormatPillTapped);
                }
                Ok(true)
            }
            ScreenGesture::Press(ButtonId::VideoStatusBadge(index)) => {
                let Some(slot) = self.badges.get_mut(usize::from(index)) else {
                    return Ok(false);
                };
                if slot.button.handle(event.state, event.data, event.time)? == ButtonEvent::Activated
                    && let Some(tool) = slot.tool
                {
                    out.actions.push(ScreenAction::StripToolTapped(tool));
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let is_video_mode = ctx.state.mode_behaviour().shutter_role == ShutterRole::Video;
        let is_recording = ctx.state.shutter().is_video_active();
        let show_idle_bar = is_video_mode
            && !is_recording
            && !ctx.state.is_settings_page_open()
            && ctx.state.panel() != PanelState::VideoFormatPopover;

        let video_layout = &ctx.geometry.config().video;
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());
        let pill_rect = video_layout.format_pill_touch_rect(shift, safe_top);
        if self.format_pill_placed != Some(pill_rect) {
            kit.move_node(self.format_pill.node(), pill_rect, ctx.geometry.screen())?;
            self.format_pill.set_frame(pill_rect)?;
            self.format_pill_placed = Some(pill_rect);
        }
        kit.set_shown(self.format_pill.node(), show_idle_bar)?;
        kit.set_interactive(self.format_pill.node(), show_idle_bar)?;

        let active_badges = if show_idle_bar {
            right_status_tools(ctx)
        } else {
            Vec::new()
        };
        let screen_width = ctx.geometry.screen().size.width;
        for (slot_idx, slot) in self.badges.iter_mut().enumerate() {
            let tool = active_badges.get(slot_idx).copied();
            if tool.is_some() {
                let rect = video_layout.right_status_badge_rect(screen_width, shift, safe_top, slot_idx);
                if self.badges_placed[slot_idx] != Some(rect) {
                    kit.move_node(slot.button.node(), rect, ctx.geometry.screen())?;
                    slot.button.set_frame(rect)?;
                    self.badges_placed[slot_idx] = Some(rect);
                }
            }
            let visible = tool.is_some();
            if slot.tool.is_some() != visible {
                kit.set_shown(slot.button.node(), visible)?;
            }
            kit.set_interactive(slot.button.node(), visible)?;
            slot.tool = tool;
        }
        Ok(())
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let is_video_mode = ctx.state.mode_behaviour().shutter_role == ShutterRole::Video;
        let is_recording = ctx.state.shutter().is_video_active();
        if !is_video_mode && !is_recording {
            return Ok(());
        }
        if !is_recording && ctx.state.panel() == PanelState::VideoFormatPopover {
            return Ok(());
        }

        let summary = ctx.state.effective_video_summary();
        let video_layout = &ctx.geometry.config().video;
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());

        if is_recording {
            let timer_rect = video_layout.recording_timer_rect(ctx.geometry.screen().size.width, shift, safe_top);
            let paused = matches!(ctx.state.shutter(), ShutterState::Paused { .. });
            let fill = if paused {
                DisplayColor::rgb(28.0 / 255.0, 28.0 / 255.0, 28.0 / 255.0)
            } else {
                ctx.tokens.colors.record_red
            };
            let timer_host = Affine2::translate(ctx.px.px(timer_rect.center().x), ctx.px.px(timer_rect.center().y));
            let timer_size = PxSize::new(ctx.px.px(timer_rect.size.width), ctx.px.px(timer_rect.size.height));
            layers.push(
                Layer::Plain,
                DrawItem::Shape(ShapeItem {
                    geometry: ShapeGeometry::RoundedRect {
                        size: timer_size,
                        corner: CornerSpec::circular(ctx.px.px(timer_rect.size.height * 0.5)),
                    },
                    transform: timer_host,
                    fill,
                    stroke: None,
                    shadow: None,
                    opacity: Opacity::OPAQUE,
                }),
            );
            let timer_text = format_recording_timer(ctx.state.video().displayed_duration_us(ctx.now));
            let timer_run = texts.run(ctx, &timer_text, TextRoleKind::Caption)?;
            layers.push(
                Layer::Content,
                centered_text(timer_run, timer_host, ctx.tokens.colors.text_primary, Opacity::OPAQUE),
            );

            if let Some(badge) = &summary.storage_badge {
                let badge_rect =
                    video_layout.recording_storage_badge_rect(ctx.geometry.screen().size.width, shift, safe_top);
                draw_storage_badge(ctx, layers, texts, badge_rect, badge)?;
            }
            return Ok(());
        }

        // Режим `VIDEO` в покое: левая плашка формата, рядом остаток памяти, справа значки статуса.
        if let Some(placement) = visuals.placement(self.format_pill.node()) {
            let visual_rect = video_layout.format_pill_visual_rect(shift, safe_top);
            let visual_placement = ui_draw::scene_bridge::NodePlacementPx {
                size: PxSize::new(ctx.px.px(visual_rect.size.width), ctx.px.px(visual_rect.size.height)),
                ..placement
            };
            let (surface, host) = single_member_material(
                ctx,
                PHOTO_SURFACE_MATERIAL,
                GlassShape::Capsule,
                &visual_placement,
                self.format_pill.press_state(ctx.now),
                "video_format_pill",
            )?;
            layers.push(Layer::Glass, surface);

            let label = match summary.color_tag {
                Some(tag) if summary.view_assist_active => format!("{} · {} · VA", summary.format_label, tag),
                Some(tag) => format!("{} · {}", summary.format_label, tag),
                None => summary.format_label.clone(),
            };
            let text_color = if summary.view_assist_active || summary.fps_clamped_from.is_some() {
                ctx.tokens.colors.focus_yellow
            } else {
                ctx.tokens.colors.text_primary
            };
            let run = texts.run(ctx, &label, TextRoleKind::Caption)?;
            layers.push(Layer::Content, centered_text(run, host, text_color, Opacity::OPAQUE));
        }

        if let Some(badge) = &summary.storage_badge {
            let badge_rect = video_layout.idle_storage_badge_rect(shift, safe_top);
            draw_storage_badge(ctx, layers, texts, badge_rect, badge)?;
        }

        self.draw_right_badges(ctx, visuals, layers, texts)?;
        Ok(())
    }

    fn draw_right_badges(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let icon_size = ctx.geometry.config().strip.icon_size_pt;
        let colors = &ctx.tokens.colors;
        let video = ctx.state.settings_view().video();
        for slot in &self.badges {
            let (Some(tool), Some(button), Some(content)) = (
                slot.tool,
                visuals.placement(slot.button.node()),
                visuals.placement(slot.content),
            ) else {
                continue;
            };
            let host = rotation_only(&content, &button, content.transform);
            match tool {
                ToolId::Torch => {
                    let color = if video.torch == video_contract::TorchVideoMode::On {
                        colors.focus_yellow
                    } else {
                        colors.text_primary
                    };
                    layers.push(
                        Layer::Content,
                        centered_icon(torch_icon(video.torch), icon_size, ctx.px, host, color, Opacity::OPAQUE),
                    );
                }
                ToolId::DualCam => {
                    layers.push(
                        Layer::Content,
                        centered_icon(
                            IconId::DualCam,
                            icon_size,
                            ctx.px,
                            host,
                            colors.focus_yellow,
                            Opacity::OPAQUE,
                        ),
                    );
                }
                ToolId::Exposure => {
                    let ev = ctx.state.exposure().bias(&ctx.state.exposure_config()).ev();
                    let label = format!("{} EV", format_ev(ev));
                    let run = texts.run(ctx, &label, TextRoleKind::Caption)?;
                    layers.push(
                        Layer::Content,
                        centered_text(run, host, colors.focus_yellow, Opacity::OPAQUE),
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn right_status_tools(ctx: &Ctx<'_>) -> Vec<ToolId> {
    let mut out = Vec::with_capacity(MAX_RIGHT_BADGES);
    if ctx.state.camera_facts().flash == FlashAvailability::Available {
        out.push(ToolId::Torch);
    }
    if ctx.state.pip().enabled() {
        out.push(ToolId::DualCam);
    }
    if ctx.state.exposure().steps() != 0 {
        out.push(ToolId::Exposure);
    }
    out
}

fn draw_storage_badge(
    ctx: &Ctx<'_>,
    layers: &mut DrawLayers,
    texts: &mut TextRuns,
    rect: Rect,
    badge: &StorageBadge,
) -> Result<(), WidgetError> {
    let colors = &ctx.tokens.colors;
    let surface_fill = DisplayColor::rgb(28.0 / 255.0, 28.0 / 255.0, 28.0 / 255.0).with_alpha(0.85);
    let (fill, text_color): (DisplayColor, DisplayColor) = match badge {
        StorageBadge::Normal(_) => (surface_fill, colors.text_primary),
        StorageBadge::Warning(_) => (surface_fill, colors.focus_yellow),
        StorageBadge::Error(_) => (colors.warning_red, colors.text_primary),
    };
    let host = Affine2::translate(ctx.px.px(rect.center().x), ctx.px.px(rect.center().y));
    layers.push(
        Layer::Plain,
        DrawItem::Shape(ShapeItem {
            geometry: ShapeGeometry::RoundedRect {
                size: PxSize::new(ctx.px.px(rect.size.width), ctx.px.px(rect.size.height)),
                corner: CornerSpec::circular(ctx.px.px(rect.size.height * 0.5)),
            },
            transform: host,
            fill,
            stroke: None,
            shadow: None,
            opacity: Opacity::OPAQUE,
        }),
    );
    let run = texts.run(ctx, badge.text(), TextRoleKind::Caption)?;
    layers.push(Layer::Content, centered_text(run, host, text_color, Opacity::OPAQUE));
    Ok(())
}
