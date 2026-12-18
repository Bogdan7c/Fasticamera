//! Верхняя панель режима `VIDEO` и активной записи (`A1`, `A2`, `VD3`, `VD15`, `14k`).
//!
//! * В покое (`Idle`): слева плашка формата (`4K · 60` + `HDR`/`LOG` + `VA`), рядом кнопка-переключатель `Dual-Cam`
//!   (жёлтый значок — включено), затем плашка остатка места / USB (`42m`, `USB · 1h 20m`, красный `USB OFF`),
//!   справа значки статуса (`Torch`, `EV`).
//! * Кнопка `Dual-Cam` шлёт `ScreenAction::DualCamToggled` — тот же обработчик, что у пункта меню инструментов.
//!   Во время записи панель покоя скрыта, а кнопка не принимает касаний (переключать режим в записи нельзя).
//! * Во время записи/паузы/замка QuickTake: по центру красная капсула таймера `00:00:00` и рядом
//!   плашка остатка памяти (жёлтая при `LowWarning`, красная при `BelowHardStop`/`USB OFF`).
//! * RAW-сцена (`sim-04`): в покое, пока кнопка записи снимет сцену, плашка формата показывает «RAW · 16 s»; в
//!   разгоне капсула жёлтая «WARM-UP 2.1», после разгона красная «RAW 0:14». Подписи решает
//!   `video::raw_scene_bar` (текст в конфиге), здесь только рисуем.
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
use video_contract::DualCamToggle;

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
use crate::video::RIGHT_STATUS_BADGE_SLOTS;
use crate::video::display::format_recording_timer;
use crate::video::facts::StorageBadge;
use crate::video::raw_scene_bar::{RawSceneCapsule, RawSceneCapsuleTone};

const MAX_RIGHT_BADGES: usize = RIGHT_STATUS_BADGE_SLOTS;

struct StatusBadgeSlot {
    button: PressButton,
    content: NodeId,
    tool: Option<ToolId>,
}

pub(crate) struct VideoTopBarWidget {
    format_pill: PressButton,
    format_pill_placed: Option<Rect>,
    dual_cam: PressButton,
    dual_cam_content: NodeId,
    dual_cam_placed: Option<Rect>,
    /// Что попросит нажатие кнопки `Dual-Cam` (обновляется на `sync` по состоянию экрана).
    dual_cam_toggle_after_tap: DualCamToggle,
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

        let dual_cam_rect = video_layout.dual_cam_button_touch_rect(shift, safe_top);
        let dual_cam_node = kit.add_node(parent, "video_dual_cam_button", dual_cam_rect, ctx.geometry.screen())?;
        let dual_cam = PressButton::attach(kit, ButtonId::VideoDualCam, dual_cam_node, dual_cam_rect, ctx)?;
        let dual_cam_content = kit.add_rotating_content(dual_cam_node, "video_dual_cam_icon")?;
        kit.set_shown(dual_cam_node, false)?;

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
            dual_cam,
            dual_cam_content,
            dual_cam_placed: Some(dual_cam_rect),
            dual_cam_toggle_after_tap: ctx.state.pip().toggle_after_tap(),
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
            ScreenGesture::Press(ButtonId::VideoDualCam) => {
                if self.dual_cam.handle(event.state, event.data, event.time)? == ButtonEvent::Activated {
                    out.actions
                        .push(ScreenAction::DualCamToggled(self.dual_cam_toggle_after_tap));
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

        // Кнопка `Dual-Cam` живёт только в панели покоя: в записи её нет и касаний она не принимает.
        let dual_cam_rect = video_layout.dual_cam_button_touch_rect(shift, safe_top);
        if self.dual_cam_placed != Some(dual_cam_rect) {
            kit.move_node(self.dual_cam.node(), dual_cam_rect, ctx.geometry.screen())?;
            self.dual_cam.set_frame(dual_cam_rect)?;
            self.dual_cam_placed = Some(dual_cam_rect);
        }
        kit.set_shown(self.dual_cam.node(), show_idle_bar)?;
        kit.set_interactive(self.dual_cam.node(), show_idle_bar)?;
        self.dual_cam_toggle_after_tap = ctx.state.pip().toggle_after_tap();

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
            // Во время сцены капсула несёт подпись и цвет сцены вместо таймера записи.
            let scene_capsule = scene_capsule(ctx);
            let (fill, timer_text_color) = timer_capsule_colors(ctx, scene_capsule.as_ref());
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
            let timer_text = match &scene_capsule {
                Some(capsule) => capsule.label.clone(),
                None => format_recording_timer(ctx.state.video().displayed_duration_us(ctx.now)),
            };
            let timer_run = texts.run(ctx, &timer_text, TextRoleKind::Caption)?;
            layers.push(
                Layer::Content,
                centered_text(timer_run, timer_host, timer_text_color, Opacity::OPAQUE),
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

            // Кнопка записи снимет сцену: плашка говорит об этом вместо подписи формата (и жёлтая, как «особый режим»).
            let scene_label = ctx
                .config
                .widgets
                .raw_scene_bar
                .armed_label(ctx.state.video().facts().raw_scene_readiness);
            let label = match (&scene_label, summary.color_tag) {
                (Some(scene), _) => scene.clone(),
                (None, Some(tag)) if summary.view_assist_active => {
                    format!("{} · {} · VA", summary.format_label, tag)
                }
                (None, Some(tag)) => format!("{} · {}", summary.format_label, tag),
                (None, None) => summary.format_label.clone(),
            };
            let text_color =
                if scene_label.is_some() || summary.view_assist_active || summary.fps_clamped_from.is_some() {
                    ctx.tokens.colors.focus_yellow
                } else {
                    ctx.tokens.colors.text_primary
                };
            let run = texts.run(ctx, &label, TextRoleKind::Caption)?;
            layers.push(Layer::Content, centered_text(run, host, text_color, Opacity::OPAQUE));
        }

        self.draw_dual_cam_button(ctx, visuals, layers)?;

        if let Some(badge) = &summary.storage_badge {
            let badge_rect = video_layout.idle_storage_badge_rect(shift, safe_top);
            draw_storage_badge(ctx, layers, texts, badge_rect, badge)?;
        }

        self.draw_right_badges(ctx, visuals, layers, texts)?;
        Ok(())
    }

    /// Кнопка `Dual-Cam`: стеклянный круг как у плашки формата и значок — жёлтый, когда режим включён.
    fn draw_dual_cam_button(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
    ) -> Result<(), WidgetError> {
        let (Some(placement), Some(content)) = (
            visuals.placement(self.dual_cam.node()),
            visuals.placement(self.dual_cam_content),
        ) else {
            return Ok(());
        };
        let video_layout = &ctx.geometry.config().video;
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());
        let visual_rect = video_layout.dual_cam_button_visual_rect(shift, safe_top);
        let visual_placement = ui_draw::scene_bridge::NodePlacementPx {
            size: PxSize::new(ctx.px.px(visual_rect.size.width), ctx.px.px(visual_rect.size.height)),
            ..placement
        };
        let (surface, _host) = single_member_material(
            ctx,
            PHOTO_SURFACE_MATERIAL,
            GlassShape::Circle,
            &visual_placement,
            self.dual_cam.press_state(ctx.now),
            "video_dual_cam_button",
        )?;
        layers.push(Layer::Glass, surface);
        let colors = &ctx.tokens.colors;
        let color = if ctx.state.pip().enabled() {
            colors.focus_yellow
        } else {
            colors.text_primary
        };
        let host = rotation_only(&content, &placement, content.transform);
        let icon_size = ctx.geometry.config().strip.icon_size_pt;
        layers.push(
            Layer::Content,
            centered_icon(IconId::DualCam, icon_size, ctx.px, host, color, Opacity::OPAQUE),
        );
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

/// Насколько проявлена красная капсула таймера, пока старт записи ждёт подтверждения рекордера: красный уже
/// обещает запись, но приглушён — ролик ещё не пишется, и таймер стоит на нуле.
const STARTING_TIMER_FILL_ALPHA: f32 = 0.45;

/// Тёмная подложка панели (пауза записи, плашка остатка места).
fn dark_surface() -> DisplayColor {
    DisplayColor::rgb(28.0 / 255.0, 28.0 / 255.0, 28.0 / 255.0)
}

/// Капсула идущей RAW-сцены; `None` — сцены нет, капсула остаётся таймером обычной записи.
fn scene_capsule(ctx: &Ctx<'_>) -> Option<RawSceneCapsule> {
    ctx.state.raw_scene_in_progress().then(|| {
        let facts = ctx.state.video().raw_scene_at(ctx.now);
        ctx.config.widgets.raw_scene_bar.capsule(facts)
    })
}

/// Заливка капсулы таймера и цвет цифр по состоянию записи.
///
/// * Пауза — тёмная капсула (как раньше), и у сцены тоже: пауза работает как в видео.
/// * Разгон сцены — жёлтая капсула с тёмным текстом: заметный не-красный цвет «ещё не готово».
/// * Старт ждёт подтверждения рекордера (`VideoScreenState::is_start_pending`) — приглушённый красный и
///   приглушённые цифры: экран уже «запускается», но честно не показывает идущую запись.
/// * Запись идёт — насыщенный красный.
fn timer_capsule_colors(ctx: &Ctx<'_>, scene: Option<&RawSceneCapsule>) -> (DisplayColor, DisplayColor) {
    let colors = &ctx.tokens.colors;
    if matches!(ctx.state.shutter(), ShutterState::Paused { .. }) {
        (dark_surface(), colors.text_primary)
    } else if scene.is_some_and(|capsule| capsule.tone == RawSceneCapsuleTone::WarmingUp) {
        (colors.focus_yellow, colors.plate_text)
    } else if ctx.state.video().is_start_pending() {
        (
            colors.record_red.with_alpha(STARTING_TIMER_FILL_ALPHA),
            colors.text_muted,
        )
    } else {
        (colors.record_red, colors.text_primary)
    }
}

fn right_status_tools(ctx: &Ctx<'_>) -> Vec<ToolId> {
    let mut out = Vec::with_capacity(MAX_RIGHT_BADGES);
    if ctx.state.camera_facts().flash == FlashAvailability::Available {
        out.push(ToolId::Torch);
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
    let surface_fill = dark_surface().with_alpha(0.85);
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
