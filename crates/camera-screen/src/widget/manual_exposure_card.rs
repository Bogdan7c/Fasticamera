//! Содержимое карточки «Выдержка + ISO» (сессия 08e): общая для `PHOTO` и раздела калибровки.
//!
//! Сверху — «×», заголовок `SHUTTER <значение>` и справа индикатор режима (`AUTO / S / ISO / M`).
//! Слева от каждой логарифмической шкалы (в одной колонке с «×») — кнопка `Auto` с волшебной
//! палочкой (`IconId::MagicWand`) и подписью в стиле панели белого.

use ui_core::geometry::Rect;
use ui_core::gesture::{GestureEvent, PanSpec, RecognizerSpec};
use ui_core::id::NodeId;
use ui_draw::color::Opacity;
use ui_draw::icons::IconId;
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::{centered_icon, centered_text};

use super::button::{ButtonEvent, PressButton};
use super::error::WidgetError;
use super::intent::ScreenGesture;
use super::kit::SceneKit;
use super::layers::{DrawLayers, Layer, VisualIndex};
use super::manual_exposure_card_site::{ManualExposureCardButton, ManualExposureCardSite};
use super::manual_exposure_geometry::ManualExposureCardVariant;
use super::manual_exposure_ruler::ManualExposureRulers;
use super::side_button::{SideButton, SideButtonLook};
use super::text_runs::TextRuns;
use super::video::shutter_presets::ShutterPresetsRow;
use super::{Ctx, Outputs};
use crate::action::ScreenAction;
use crate::manual_exposure_display::{
    AUTO_PILL_LABEL, ISO_LABEL, SHUTTER_LABEL, format_iso_or_missing, format_shutter_or_missing,
};

/// Параметры отрисовки строки заголовка одной оси выдержки или ISO.
struct AxisHeaderParams<'a> {
    card_host: Affine2,
    card_rect: Rect,
    row_center: ui_core::geometry::Point,
    title: &'a str,
    value: &'a str,
    value_color: ui_draw::color::DisplayColor,
    opacity: Opacity,
}

/// Кнопка `Auto` одной оси: касаемая область + поворачивающийся (в `PHOTO`) узел иконки.
struct AutoIconButton {
    button: PressButton,
    content: NodeId,
}

/// Содержимое карточки «Выдержка + ISO».
pub(crate) struct ManualExposureCardWidget {
    site: ManualExposureCardSite,
    node: NodeId,
    close: SideButton,
    shutter_auto: AutoIconButton,
    iso_auto: AutoIconButton,
    presets: ShutterPresetsRow,
    rulers: ManualExposureRulers,
    variant: ManualExposureCardVariant,
}

impl ManualExposureCardWidget {
    pub(crate) fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        parent: NodeId,
        site: ManualExposureCardSite,
    ) -> Result<Self, WidgetError> {
        let geometry = site.geometry();
        let variant = site.variant_for(ctx.state);
        let rect = geometry.manual_exposure_card_for(variant);
        let node = kit.add_node(parent, "manual_exposure_card", rect, geometry.screen())?;
        let (close_direction, close_gesture) = site.close_pan();
        kit.add_recognizer(
            node,
            RecognizerSpec::Pan(PanSpec {
                direction: close_direction,
                ..PanSpec::default()
            }),
            close_gesture,
        )?;
        let close = SideButton::build(
            kit,
            ctx,
            (node, rect),
            (
                site.button_id(ManualExposureCardButton::Close),
                geometry.manual_exposure_close_button_for(variant),
            ),
            site.icon_turn(),
        )?;
        let shutter_auto = Self::build_auto_button(
            kit,
            ctx,
            (node, rect),
            &site,
            (
                "manual_shutter_auto",
                geometry.manual_exposure_shutter_auto_touch_for(variant),
            ),
            ManualExposureCardButton::ShutterAuto,
        )?;
        let iso_auto = Self::build_auto_button(
            kit,
            ctx,
            (node, rect),
            &site,
            ("manual_iso_auto", geometry.manual_exposure_iso_auto_touch_for(variant)),
            ManualExposureCardButton::IsoAuto,
        )?;
        let presets = ShutterPresetsRow::build(kit, ctx, (node, rect))?;
        let rulers = ManualExposureRulers::build(kit, ctx, (node, rect), &site)?;
        kit.set_interactive(node, false)?;
        Ok(Self {
            site,
            node,
            close,
            shutter_auto,
            iso_auto,
            presets,
            rulers,
            variant,
        })
    }

    fn build_auto_button(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        (parent, parent_rect): (NodeId, Rect),
        site: &ManualExposureCardSite,
        (name, frame): (&'static str, Rect),
        kind: ManualExposureCardButton,
    ) -> Result<AutoIconButton, WidgetError> {
        let node = kit.add_node(parent, name, frame, parent_rect)?;
        let button = PressButton::attach(kit, site.button_id(kind), node, frame, ctx)?;
        let content = site.icon_node(kit, node, "manual_auto_icon")?;
        kit.set_interactive(node, false)?;
        Ok(AutoIconButton { button, content })
    }

    pub(crate) fn handle_gesture(
        &mut self,
        kit: &SceneKit,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        if self.presets.handle_gesture(event, out)? {
            return Ok(true);
        }
        if let ScreenGesture::Press(id) = event.intent {
            match self.site.button_of(id) {
                Some(ManualExposureCardButton::Close) => {
                    let data = self.site.press_data(kit, self.close.button.node(), event.data);
                    if self.close.button.handle(event.state, data, event.time)? == ButtonEvent::Activated {
                        out.actions.push(ScreenAction::SubmenuBackRequested);
                    }
                    return Ok(true);
                }
                Some(ManualExposureCardButton::ShutterAuto) => {
                    let data = self.site.press_data(kit, self.shutter_auto.button.node(), event.data);
                    if self.shutter_auto.button.handle(event.state, data, event.time)? == ButtonEvent::Activated {
                        out.actions.push(ScreenAction::ManualShutterAutoTapped);
                    }
                    return Ok(true);
                }
                Some(ManualExposureCardButton::IsoAuto) => {
                    let data = self.site.press_data(kit, self.iso_auto.button.node(), event.data);
                    if self.iso_auto.button.handle(event.state, data, event.time)? == ButtonEvent::Activated {
                        out.actions.push(ScreenAction::ManualIsoAutoTapped);
                    }
                    return Ok(true);
                }
                None => {}
            }
        }
        self.rulers.handle_gesture(event)
    }

    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>, open: bool) -> Result<(), WidgetError> {
        let next_variant = self.site.variant_for(ctx.state);
        if next_variant != self.variant {
            self.variant = next_variant;
            let geometry = self.site.geometry();
            let card_rect = geometry.manual_exposure_card_for(next_variant);
            kit.move_node(self.node, card_rect, geometry.screen())?;
            let close_rect = geometry.manual_exposure_close_button_for(next_variant);
            kit.move_node(self.close.button.node(), close_rect, card_rect)?;
            self.close.button.set_frame(close_rect)?;
            let shutter_auto_rect = geometry.manual_exposure_shutter_auto_touch_for(next_variant);
            kit.move_node(self.shutter_auto.button.node(), shutter_auto_rect, card_rect)?;
            self.shutter_auto.button.set_frame(shutter_auto_rect)?;
            let iso_auto_rect = geometry.manual_exposure_iso_auto_touch_for(next_variant);
            kit.move_node(self.iso_auto.button.node(), iso_auto_rect, card_rect)?;
            self.iso_auto.button.set_frame(iso_auto_rect)?;
            self.rulers.relayout(kit, card_rect, next_variant)?;
        }
        let card_rect = self.site.geometry().manual_exposure_card_for(self.variant);
        let presets_visible = self.variant == ManualExposureCardVariant::VideoWithPresets;
        self.presets.sync(kit, ctx, (card_rect, open, presets_visible))?;
        self.rulers.sync(ctx);
        kit.set_interactive(self.node, open)?;
        kit.set_interactive(self.close.button.node(), open)?;
        kit.set_interactive(self.shutter_auto.button.node(), open)?;
        kit.set_interactive(self.iso_auto.button.node(), open)?;
        self.rulers.set_active(kit, open)
    }

    pub(crate) fn advance(&mut self, ctx: &Ctx<'_>, out: &mut Outputs) {
        self.rulers.advance(ctx, out);
    }

    pub(crate) fn invalid_values(&self) -> u64 {
        self.rulers.invalid_values()
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
        (alpha, slide_px): (f32, f32),
    ) -> Result<(), WidgetError> {
        let Some(card_placement) = visuals.placement(self.node) else {
            return Ok(());
        };
        let opacity = Opacity::new(alpha.clamp(0.0, 1.0))
            .map_err(|_| WidgetError::Inconsistent("прозрачность карточки выдержки вне 0..1".to_owned()))?;
        self.close.draw(
            ctx,
            visuals,
            layers,
            SideButtonLook {
                icon: IconId::Close,
                rotation: Affine2::IDENTITY,
                content_alpha: alpha,
                slide_px,
                extra_opacity: 1.0,
            },
        )?;
        let slide = Affine2::translate(0.0, slide_px);
        let card_host = self.site.offset_placed(card_placement.transform, slide);
        let card_rect = self.site.geometry().manual_exposure_card_for(self.variant);
        let facts = ctx.state.camera_facts().manual_exposure;
        let colors = &ctx.tokens.colors;

        // Шапка выдержки: «×» слева, `SHUTTER   1/20` по центру, справа сверху индикатор режима (`AUTO / S / ISO / M`).
        let shutter_value = format_shutter_or_missing(facts.displayed_shutter());
        let shutter_color = if facts.shutter_control.is_auto() {
            colors.text_primary
        } else {
            colors.focus_yellow
        };
        self.draw_axis_header(
            ctx,
            AxisHeaderParams {
                card_host,
                card_rect,
                row_center: self
                    .site
                    .geometry()
                    .manual_exposure_shutter_header_center_for(self.variant),
                title: SHUTTER_LABEL,
                value: &shutter_value,
                value_color: shutter_color,
                opacity,
            },
            layers,
            texts,
        )?;
        let mode = facts.mode();
        let mode_center = self.site.geometry().manual_exposure_mode_badge_center_for(self.variant);
        let mode_offset = Affine2::translate(
            ctx.px.px(mode_center.x - card_rect.center().x),
            ctx.px.px(mode_center.y - card_rect.center().y),
        );
        let mode_run = texts.run(ctx, mode.short_label(), TextRoleKind::CardTitle)?;
        let mode_color = if mode.is_manual_any() {
            colors.focus_yellow
        } else {
            colors.text_muted
        };
        layers.push(
            Layer::Content,
            centered_text(mode_run, mode_offset.then(card_host), mode_color, opacity),
        );

        self.presets.draw(
            ctx,
            visuals,
            layers,
            texts,
            (
                opacity,
                slide_px,
                self.variant == ManualExposureCardVariant::VideoWithPresets,
            ),
        )?;

        // Кнопка `Auto` выдержки (волшебная палочка как в карточке белого) слева от линейки.
        self.draw_auto_icon(
            ctx,
            visuals,
            (&self.shutter_auto, facts.shutter_control.is_auto()),
            (opacity, slide_px),
            layers,
            texts,
        )?;

        // Шапка ISO: `ISO   400` по центру, кнопка `Auto` ISO слева от линейки.
        let iso_value = format_iso_or_missing(facts.displayed_iso());
        let iso_color = if facts.iso_control.is_auto() {
            colors.text_primary
        } else {
            colors.focus_yellow
        };
        self.draw_axis_header(
            ctx,
            AxisHeaderParams {
                card_host,
                card_rect,
                row_center: self.site.geometry().manual_exposure_iso_header_center_for(self.variant),
                title: ISO_LABEL,
                value: &iso_value,
                value_color: iso_color,
                opacity,
            },
            layers,
            texts,
        )?;
        self.draw_auto_icon(
            ctx,
            visuals,
            (&self.iso_auto, facts.iso_control.is_auto()),
            (opacity, slide_px),
            layers,
            texts,
        )?;

        self.rulers.draw(ctx, visuals, layers, (alpha, slide_px))
    }

    fn draw_axis_header(
        &self,
        ctx: &Ctx<'_>,
        params: AxisHeaderParams<'_>,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let AxisHeaderParams {
            card_host,
            card_rect,
            row_center,
            title,
            value,
            value_color,
            opacity,
        } = params;
        let layout = &ctx.geometry.config().manual_exposure_card;
        let gap_px = ctx.px.px(layout.header_label_value_gap_pt);
        let title_run = texts.run(ctx, title, TextRoleKind::CardTitle)?.clone();
        let value_run = texts.run(ctx, value, TextRoleKind::CardOption)?;
        let total_px = title_run.advance_px + gap_px + value_run.advance_px;
        let left_px = -total_px * 0.5;
        let row_offset = Affine2::translate(
            ctx.px.px(row_center.x - card_rect.center().x),
            ctx.px.px(row_center.y - card_rect.center().y),
        );
        let row_host = row_offset.then(card_host);
        let title_host = Affine2::translate(left_px + title_run.advance_px * 0.5, 0.0).then(row_host);
        let value_host = Affine2::translate(
            left_px + title_run.advance_px + gap_px + value_run.advance_px * 0.5,
            0.0,
        )
        .then(row_host);
        layers.push(
            Layer::Content,
            centered_text(&title_run, title_host, ctx.tokens.colors.text_muted, opacity),
        );
        layers.push(
            Layer::Content,
            centered_text(value_run, value_host, value_color, opacity),
        );
        Ok(())
    }

    fn draw_auto_icon(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        (auto, is_auto): (&AutoIconButton, bool),
        (opacity, slide_px): (Opacity, f32),
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let (Some(button), Some(content)) = (visuals.placement(auto.button.node()), visuals.placement(auto.content))
        else {
            return Ok(());
        };
        let layout = &ctx.geometry.config().manual_exposure_card;
        let colors = &ctx.tokens.colors;
        let color = if is_auto {
            colors.focus_yellow
        } else {
            colors.text_primary
        };
        let press = auto.button.press_state(ctx.now);
        let scale = 1.0 + ctx.tokens.glass.button.press.scale_gain * press.amount.clamp(0.0, 1.0);
        let placed = |base: Affine2, dy_pt: f64| {
            let transform = self
                .site
                .offset_placed(base, Affine2::translate(0.0, ctx.px.px(dy_pt) + slide_px));
            Affine2::uniform_scale(scale).then(transform)
        };
        layers.push(
            Layer::Content,
            centered_icon(
                IconId::MagicWand,
                layout.auto_icon_size_pt,
                ctx.px,
                placed(content.transform, layout.auto_icon_offset_pt),
                color,
                opacity,
            ),
        );
        let run = texts.run(ctx, AUTO_PILL_LABEL, TextRoleKind::Caption)?;
        layers.push(
            Layer::Content,
            centered_text(
                run,
                placed(button.transform, layout.auto_label_offset_pt),
                color,
                opacity,
            ),
        );
        Ok(())
    }
}
