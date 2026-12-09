//! Выпадающий поповер формата видео (`4K · FPS · SDR/HDR/LOG · View Assist`, `A1`, `[measured: R00 t=124.0]`).
//!
//! Использует `PHOTO_SURFACE_MATERIAL` (`0` размытых стеклянных групп). Избранные варианты подсвечены
//! `#FAD003` (`focus_yellow`). Строка `ASSIST` видна только при выборе профиля `ACEScct LOG`.

use ui_core::gesture::GestureEvent;
use ui_core::id::NodeId;
use ui_draw::color::Opacity;
use ui_draw::draw_list::{DrawItem, ShapeItem};
use ui_draw::geometry::PxSize;
use ui_draw::shape::{CornerSpec, ShapeGeometry};
use ui_draw::transform::Affine2;
use ui_kit::panel_morph::{PanelMorph, PanelMorphSpec, PanelPhase};
use ui_kit::tokens::{MotionToken, TextRoleKind};
use ui_kit::view::{centered_text, panel_material_hosted};
use video_contract::{VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode};

use super::super::button::{ButtonEvent, PressButton};
use super::super::error::{WidgetError, element};
use super::super::intent::{ButtonId, ScreenGesture};
use super::super::kit::SceneKit;
use super::super::layers::{DrawLayers, Layer, VisualIndex};
use super::super::text_runs::TextRuns;
use super::super::{Ctx, Outputs, PHOTO_SURFACE_MATERIAL};
use crate::action::ScreenAction;
use crate::state::PanelState;

const ROWS_MAX: usize = 4;
const COLS_MAX: usize = 4;

const RES_OPTIONS: [VideoResolution; 3] = [VideoResolution::P720, VideoResolution::P1080, VideoResolution::Uhd4K];
const FPS_OPTIONS: [VideoFps; 4] = [VideoFps::Fps24, VideoFps::Fps30, VideoFps::Fps50, VideoFps::Fps60];
const COLOR_OPTIONS: [VideoColorProfile; 3] = [
    VideoColorProfile::Sdr8Rec709,
    VideoColorProfile::Hdr10Hlg,
    VideoColorProfile::LogAcescct,
];
const ASSIST_OPTIONS: [ViewAssistMode; 2] = [ViewAssistMode::FlatLog, ViewAssistMode::Rec709Preview];

pub(crate) struct VideoFormatPopoverWidget {
    container: NodeId,
    buttons: [[PressButton; COLS_MAX]; ROWS_MAX],
    morph: Option<PanelMorph>,
    open_wanted: bool,
    laid_out_rows: usize,
    laid_out_shift_bits: u64,
    laid_out_safe_top_bits: u64,
}

impl VideoFormatPopoverWidget {
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        let layout = &ctx.geometry.config().video;
        let screen_width = ctx.geometry.screen().size.width;
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());
        let rows = row_count(ctx.state.settings_view().video().color);
        let popover_rect = layout.format_popover_rect(screen_width, shift, safe_top, rows);

        let container = kit.add_node(parent, "video_format_popover", popover_rect, ctx.geometry.screen())?;
        kit.set_interactive(container, false)?;

        let mut make_row = |row: usize| -> Result<[PressButton; COLS_MAX], WidgetError> {
            let mut make_col = |col: usize| -> Result<PressButton, WidgetError> {
                let rect = layout.format_popover_option_rect(popover_rect, row, col);
                let node = kit.add_node(container, "video_popover_option", rect, popover_rect)?;
                let button = PressButton::attach(
                    kit,
                    ButtonId::VideoPopoverOption {
                        row: row as u8,
                        col: col as u8,
                    },
                    node,
                    rect,
                    ctx,
                )?;
                kit.set_shown(node, false)?;
                Ok(button)
            };
            Ok([make_col(0)?, make_col(1)?, make_col(2)?, make_col(3)?])
        };

        Ok(Self {
            container,
            buttons: [make_row(0)?, make_row(1)?, make_row(2)?, make_row(3)?],
            morph: None,
            open_wanted: false,
            laid_out_rows: rows,
            laid_out_shift_bits: shift.to_bits(),
            laid_out_safe_top_bits: safe_top.to_bits(),
        })
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        let ScreenGesture::Press(ButtonId::VideoPopoverOption { row, col }) = event.intent else {
            return Ok(false);
        };
        let Some(button) = self
            .buttons
            .get_mut(usize::from(row))
            .and_then(|cols| cols.get_mut(usize::from(col)))
        else {
            return Ok(false);
        };
        if button.handle(event.state, event.data, event.time)? == ButtonEvent::Activated {
            match (row, usize::from(col)) {
                (0, c) if c < RES_OPTIONS.len() => {
                    out.actions.push(ScreenAction::VideoResolutionSelected(RES_OPTIONS[c]));
                }
                (1, c) if c < FPS_OPTIONS.len() => {
                    out.actions.push(ScreenAction::VideoFpsSelected(FPS_OPTIONS[c]));
                }
                (2, c) if c < COLOR_OPTIONS.len() => {
                    out.actions
                        .push(ScreenAction::VideoColorProfileSelected(COLOR_OPTIONS[c]));
                }
                (3, c) if c < ASSIST_OPTIONS.len() => {
                    out.actions.push(ScreenAction::VideoViewAssistToggled);
                }
                _ => {}
            }
        }
        Ok(true)
    }

    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let video = ctx.state.settings_view().video();
        let rows = row_count(video.color);
        let shift = ctx.geometry.bottom_shift_pt();
        let safe_top = ctx.geometry.safe_top_pt(ctx.state.safe_area());
        let layout = &ctx.geometry.config().video;
        let popover_rect = layout.format_popover_rect(ctx.geometry.screen().size.width, shift, safe_top, rows);

        let geometry_changed = rows != self.laid_out_rows
            || shift.to_bits() != self.laid_out_shift_bits
            || safe_top.to_bits() != self.laid_out_safe_top_bits;
        if geometry_changed {
            self.laid_out_rows = rows;
            self.laid_out_shift_bits = shift.to_bits();
            self.laid_out_safe_top_bits = safe_top.to_bits();
            kit.move_node(self.container, popover_rect, ctx.geometry.screen())?;
            for row in 0..ROWS_MAX {
                for col in 0..COLS_MAX {
                    let rect = layout.format_popover_option_rect(popover_rect, row, col);
                    kit.move_node(self.buttons[row][col].node(), rect, popover_rect)?;
                    self.buttons[row][col].set_frame(rect)?;
                }
            }
            if self.open_wanted {
                let mut morph = PanelMorph::new(
                    PanelMorphSpec::in_place(
                        popover_rect,
                        layout.format_popover_corner_radius_pt,
                        MotionToken::Snappy,
                    ),
                    &ctx.environment(popover_rect.size.height),
                    ctx.now,
                )
                .map_err(element("поповер формата видео"))?;
                morph.open(ctx.now).map_err(element("поповер формата видео"))?;
                self.morph = Some(morph);
            }
        }

        let open = ctx.state.panel() == PanelState::VideoFormatPopover;
        if open && !self.open_wanted {
            self.open_wanted = true;
            let mut morph = PanelMorph::new(
                PanelMorphSpec::in_place(
                    popover_rect,
                    layout.format_popover_corner_radius_pt,
                    MotionToken::Snappy,
                ),
                &ctx.environment(popover_rect.size.height),
                ctx.now,
            )
            .map_err(element("поповер формата видео"))?;
            morph.open(ctx.now).map_err(element("поповер формата видео"))?;
            self.morph = Some(morph);
        } else if !open && self.open_wanted {
            self.open_wanted = false;
            if let Some(morph) = &mut self.morph {
                morph.close(ctx.now).map_err(element("поповер формата видео"))?;
            }
        }

        kit.set_interactive(self.container, open)?;
        for row in 0..ROWS_MAX {
            let cols = option_count_for_row(row);
            for col in 0..COLS_MAX {
                let visible = open && row < rows && col < cols;
                kit.set_shown(self.buttons[row][col].node(), visible)?;
                kit.set_interactive(self.buttons[row][col].node(), visible)?;
            }
        }
        Ok(())
    }

    pub(crate) fn advance(&mut self, ctx: &Ctx<'_>) {
        if let Some(morph) = &mut self.morph {
            morph.advance(ctx.now);
            let _events = morph.drain_events();
            if !self.open_wanted && morph.phase(ctx.now) == PanelPhase::Closed {
                self.morph = None;
            }
        }
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let Some(morph) = &self.morph else {
            return Ok(());
        };
        let snapshot = morph.snapshot(ctx.now);
        if snapshot.phase == PanelPhase::Closed {
            return Ok(());
        }
        layers.push(
            Layer::Glass,
            panel_material_hosted(&snapshot, ctx.tokens, PHOTO_SURFACE_MATERIAL, ctx.px, Affine2::IDENTITY)?,
        );
        let alpha = snapshot.content_opacity.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return Ok(());
        }
        let Ok(opacity) = Opacity::new(alpha) else {
            return Ok(());
        };
        let slide_px = ctx.px.px(snapshot.content_offset_pt);
        let slide = Affine2::translate(0.0, slide_px);

        let video = ctx.state.settings_view().video();
        let rows = row_count(video.color);
        let layout = &ctx.geometry.config().video;
        let popover_rect = layout.format_popover_rect(
            ctx.geometry.screen().size.width,
            ctx.geometry.bottom_shift_pt(),
            ctx.geometry.safe_top_pt(ctx.state.safe_area()),
            rows,
        );
        let colors = &ctx.tokens.colors;
        let row_titles = ["RES", "FPS", "COLOR", "ASSIST"];
        let chip_size = PxSize::new(ctx.px.px(layout.format_popover_option_width_pt - 6.0), ctx.px.px(30.0));
        let corner = CornerSpec::circular(ctx.px.px(15.0));

        for (row, title) in row_titles.iter().take(rows).enumerate() {
            let label_center = layout.format_popover_row_label_center(popover_rect, row);
            let title_run = texts.run(ctx, title, TextRoleKind::CardTitle)?;
            let label_host = Affine2::translate(
                ctx.px.px(label_center.x) + title_run.advance_px * 0.5,
                ctx.px.px(label_center.y) + slide_px,
            );
            layers.push(
                Layer::Content,
                centered_text(title_run, label_host, colors.text_muted, opacity),
            );

            let cols = option_count_for_row(row);
            for col in 0..cols {
                let Some(placement) = visuals.placement(self.buttons[row][col].node()) else {
                    continue;
                };
                let (text, selected) = option_face(&video, row, col);
                let host = placement.transform.then(slide);
                if selected {
                    layers.push(
                        Layer::Content,
                        DrawItem::Shape(ShapeItem {
                            geometry: ShapeGeometry::RoundedRect {
                                size: chip_size,
                                corner,
                            },
                            transform: host,
                            fill: colors.focus_yellow,
                            stroke: None,
                            shadow: None,
                            opacity,
                        }),
                    );
                }
                let run = texts.run(ctx, text, TextRoleKind::Caption)?;
                let text_color = if selected {
                    colors.plate_text
                } else {
                    colors.text_primary
                };
                layers.push(Layer::Content, centered_text(run, host, text_color, opacity));
            }
        }
        Ok(())
    }
}

const fn row_count(color: VideoColorProfile) -> usize {
    if matches!(color, VideoColorProfile::LogAcescct) {
        4
    } else {
        3
    }
}

const fn option_count_for_row(row: usize) -> usize {
    match row {
        0 => RES_OPTIONS.len(),
        1 => FPS_OPTIONS.len(),
        2 => COLOR_OPTIONS.len(),
        3 => ASSIST_OPTIONS.len(),
        _ => 0,
    }
}

fn option_face(video: &settings_contract::VideoSettings, row: usize, col: usize) -> (&'static str, bool) {
    match row {
        0 => {
            let r = RES_OPTIONS[col];
            (
                match r {
                    VideoResolution::P720 => "720p",
                    VideoResolution::P1080 => "HD",
                    VideoResolution::Uhd4K => "4K",
                },
                video.resolution == r,
            )
        }
        1 => {
            let f = FPS_OPTIONS[col];
            (
                match f {
                    VideoFps::Fps24 => "24",
                    VideoFps::Fps30 => "30",
                    VideoFps::Fps50 => "50",
                    VideoFps::Fps60 => "60",
                    VideoFps::Fps120 => "120",
                },
                video.fps == f,
            )
        }
        2 => {
            let c = COLOR_OPTIONS[col];
            (
                match c {
                    VideoColorProfile::Sdr8Rec709 => "SDR",
                    VideoColorProfile::Hdr10Hlg | VideoColorProfile::Hdr10Pq => "HDR",
                    VideoColorProfile::LogAcescct => "LOG",
                },
                match c {
                    VideoColorProfile::Hdr10Hlg => {
                        matches!(video.color, VideoColorProfile::Hdr10Hlg | VideoColorProfile::Hdr10Pq)
                    }
                    other => video.color == other,
                },
            )
        }
        3 => {
            let m = ASSIST_OPTIONS[col];
            (
                match m {
                    ViewAssistMode::FlatLog => "FLAT",
                    ViewAssistMode::Rec709Preview => "709",
                },
                video.view_assist == m,
            )
        }
        _ => ("", false),
    }
}
