//! Две одновременные логарифмические шкалы карточки «Выдержка + ISO» (сессия 08e).
//!
//! Верхняя линейка ведёт выдержку, нижняя — ISO; обе работают независимо в `1/3`-стопах
//! на реальных диапазонах активной камеры (`manual_exposure_scale.rs`), со слежением за
//! живыми фактами и защитой от эха (`AxisFollower`).

use std::num::NonZeroU32;

use camera_contract::control::{ExposureTime, Iso};
use ui_core::geometry::Rect;
use ui_core::gesture::{GestureEvent, PanSpec, RecognizerSpec};
use ui_core::id::NodeId;
use ui_draw::scene_bridge::NodePlacementPx;
use ui_draw::transform::Affine2;
use ui_kit::pan::PanUpdate;
use ui_kit::ruler::{GatedEvent, RulerControl, RulerFeel, RulerSpec};
use ui_kit::tokens::ScaleDensity;
use ui_kit::value::{ContinuousLinear, LinearLimits};

use super::error::{WidgetError, element};
use super::intent::ScreenGesture;
use super::kit::SceneKit;
use super::layers::{DrawLayers, Layer, VisualIndex};
use super::manual_exposure_card_site::ManualExposureCardSite;
use super::white_follow::{AxisFollower, EchoRules, FollowVerdict};
use super::{Ctx, Outputs};
use crate::action::ScreenAction;
use crate::manual_exposure_scale::{
    MAJOR_TICK_EVERY_THIRD_STOPS, fallback_iso_limits, fallback_shutter_limits, iso_limits_of, iso_to_third_stops,
    shutter_limits_of, shutter_to_third_stops, third_stops_to_iso, third_stops_to_shutter,
};

/// Состояние одной непрерывной шкалы (`Выдержка` или `ISO`).
struct LogAxisRuler {
    node: NodeId,
    pan_gesture: ScreenGesture,
    control: RulerControl<ContinuousLinear>,
    follower: AxisFollower,
    pan_active: bool,
    what: &'static str,
}

impl LogAxisRuler {
    fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        (card_node, card_rect): (NodeId, Rect),
        (name, rect): (&'static str, Rect),
        (direction, pan_gesture): (ui_core::gesture::PanDirection, ScreenGesture),
        (initial_value, limits): (f64, LinearLimits),
        what: &'static str,
    ) -> Result<Self, WidgetError> {
        let node = kit.add_node(card_node, name, rect, card_rect)?;
        kit.add_recognizer(
            node,
            RecognizerSpec::Pan(PanSpec {
                direction,
                ..PanSpec::default()
            }),
            pan_gesture,
        )?;
        kit.set_interactive(node, false)?;
        let major_every_steps = NonZeroU32::new(MAJOR_TICK_EVERY_THIRD_STOPS)
            .ok_or_else(|| WidgetError::Inconsistent("шаг 0".to_owned()))?;
        let spec = RulerSpec {
            model: ContinuousLinear::new(1.0, limits).map_err(element(what))?,
            density: ScaleDensity::Ruler,
            major_every_steps,
            feel: RulerFeel::default(),
        };
        let clamped_initial = initial_value.clamp(limits.min, limits.max);
        let control = RulerControl::new(spec, clamped_initial, &ctx.environment(rect.size.width), ctx.now)
            .map_err(element(what))?;
        Ok(Self {
            node,
            pan_gesture,
            control,
            follower: AxisFollower::default(),
            pan_active: false,
            what,
        })
    }

    fn set_active(&mut self, kit: &mut SceneKit, active: bool) -> Result<(), WidgetError> {
        kit.set_interactive(self.node, active)
    }

    fn handle_gesture(
        &mut self,
        site: &ManualExposureCardSite,
        event: &GestureEvent<ScreenGesture>,
    ) -> Result<bool, WidgetError> {
        if event.intent != self.pan_gesture {
            return Ok(false);
        }
        let Some(update) = PanUpdate::from_gesture(event.state, event.data).map_err(element(self.what))? else {
            return Ok(true);
        };
        let update = site.scale_pan(update);
        match update {
            PanUpdate::Began { .. } => self.pan_active = true,
            PanUpdate::Changed { .. } | PanUpdate::Ended { .. } if !self.pan_active => return Ok(true),
            PanUpdate::Ended { .. } | PanUpdate::Cancelled => {
                if !self.pan_active {
                    return Ok(true);
                }
                self.pan_active = false;
            }
            PanUpdate::Changed { .. } => {}
        }
        self.control.apply_pan(event.time, update).map_err(element(self.what))?;
        Ok(true)
    }

    fn follow_fact(&mut self, fact: Option<f64>, limits: LinearLimits, rules: &EchoRules, ctx: &Ctx<'_>) -> u64 {
        let mut rejected = 0;
        if self.control.retarget_limits(limits, ctx.now).is_err() {
            rejected += 1;
        }
        let Some(fact) = fact else {
            return rejected;
        };
        let verdict = self
            .follower
            .on_fact(fact, self.control.is_finger_driven(), ctx.now, rules);
        let verdict = match verdict {
            FollowVerdict::Stay => self
                .follower
                .reconcile(fact, self.control.is_finger_driven(), ctx.now, rules)
                .map_or(FollowVerdict::Stay, FollowVerdict::Follow),
            follow @ FollowVerdict::Follow(_) => follow,
        };
        if let FollowVerdict::Follow(value) = verdict
            && self
                .control
                .show_exact_value(
                    value,
                    ctx.config.widgets.manual_exposure_card.follow_tolerance_units,
                    ctx.now,
                )
                .is_err()
        {
            rejected += 1;
        }
        rejected
    }

    fn cancel_drag(&mut self, ctx: &Ctx<'_>) -> u64 {
        if !self.pan_active {
            return 0;
        }
        self.pan_active = false;
        if self.control.is_finger_driven() && self.control.apply_pan(ctx.now, PanUpdate::Cancelled).is_err() {
            1
        } else {
            0
        }
    }

    fn advance(&mut self, rules: &EchoRules, ctx: &Ctx<'_>, out: &mut Outputs, intents_allowed: bool) -> Vec<f64> {
        let mut values = Vec::new();
        for event in self.control.advance(ctx.now) {
            if !intents_allowed {
                continue;
            }
            match event {
                GatedEvent::FingerValue(value) => {
                    self.follower.note_sent(value, ctx.now, rules);
                    values.push(value);
                }
                GatedEvent::Haptic(pattern) => out.haptics.push(pattern),
            }
        }
        values
    }

    fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        site: &ManualExposureCardSite,
        (content_alpha, slide_px): (f32, f32),
    ) -> Result<(), WidgetError> {
        let Some(node_placement) = visuals.placement(self.node) else {
            return Ok(());
        };
        let slide = Affine2::translate(0.0, slide_px);
        let placement = NodePlacementPx {
            transform: site.offset_placed(node_placement.transform, slide),
            opacity: (node_placement.opacity * content_alpha).clamp(0.0, 1.0),
            ..node_placement
        };
        let items = self
            .control
            .items(&placement, ctx.now, ctx.px, &ctx.tokens.ruler, &ctx.tokens.colors)?;
        layers.extend(Layer::Content, items);
        Ok(())
    }
}

/// Пара одновременных логарифмических шкал карточки «Выдержка + ISO».
pub(crate) struct ManualExposureRulers {
    shutter: LogAxisRuler,
    iso: LogAxisRuler,
    last_sent_shutter: Option<ExposureTime>,
    last_sent_iso: Option<Iso>,
    invalid_values: u64,
    site: ManualExposureCardSite,
}

impl ManualExposureRulers {
    pub(crate) fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        card_node_and_rect: (NodeId, Rect),
        site: &ManualExposureCardSite,
    ) -> Result<Self, WidgetError> {
        let facts = ctx.state.camera_facts().manual_exposure;
        let ranges = facts.supported_ranges();
        let shutter_limits = ranges
            .and_then(shutter_limits_of)
            .unwrap_or_else(fallback_shutter_limits);
        let iso_limits = ranges.and_then(iso_limits_of).unwrap_or_else(fallback_iso_limits);
        let initial_shutter = facts
            .displayed_shutter()
            .map_or((shutter_limits.min + shutter_limits.max) * 0.5, shutter_to_third_stops);
        let initial_iso = facts.displayed_iso().map_or(iso_limits.min, iso_to_third_stops);

        let shutter = LogAxisRuler::build(
            kit,
            ctx,
            card_node_and_rect,
            ("manual_shutter_ruler", site.geometry().manual_exposure_shutter_ruler()),
            site.shutter_ruler_pan(),
            (initial_shutter, shutter_limits),
            "шкала выдержки",
        )?;
        let iso = LogAxisRuler::build(
            kit,
            ctx,
            card_node_and_rect,
            ("manual_iso_ruler", site.geometry().manual_exposure_iso_ruler()),
            site.iso_ruler_pan(),
            (initial_iso, iso_limits),
            "шкала ISO",
        )?;
        Ok(Self {
            shutter,
            iso,
            last_sent_shutter: None,
            last_sent_iso: None,
            invalid_values: 0,
            site: site.clone(),
        })
    }

    pub(crate) fn set_active(&mut self, kit: &mut SceneKit, active: bool) -> Result<(), WidgetError> {
        self.shutter.set_active(kit, active)?;
        self.iso.set_active(kit, active)
    }

    pub(crate) fn relayout(
        &self,
        kit: &mut SceneKit,
        card_rect: Rect,
        variant: super::manual_exposure_geometry::ManualExposureCardVariant,
    ) -> Result<(), WidgetError> {
        kit.move_node(
            self.shutter.node,
            self.site.geometry().manual_exposure_shutter_ruler_for(variant),
            card_rect,
        )?;
        kit.move_node(
            self.iso.node,
            self.site.geometry().manual_exposure_iso_ruler_for(variant),
            card_rect,
        )
    }

    pub(crate) fn handle_gesture(&mut self, event: &GestureEvent<ScreenGesture>) -> Result<bool, WidgetError> {
        Ok(self.shutter.handle_gesture(&self.site, event)? || self.iso.handle_gesture(&self.site, event)?)
    }

    pub(crate) fn sync(&mut self, ctx: &Ctx<'_>) {
        if !self.site.is_open(ctx.state) {
            self.invalid_values += self.shutter.cancel_drag(ctx);
            self.invalid_values += self.iso.cancel_drag(ctx);
            self.last_sent_shutter = None;
            self.last_sent_iso = None;
        }
        let facts = ctx.state.camera_facts().manual_exposure;
        let ranges = facts.supported_ranges();
        let shutter_limits = ranges
            .and_then(shutter_limits_of)
            .unwrap_or_else(fallback_shutter_limits);
        let iso_limits = ranges.and_then(iso_limits_of).unwrap_or_else(fallback_iso_limits);
        let rules = EchoRules::from_manual_exposure_layout(&ctx.config.widgets.manual_exposure_card);
        self.invalid_values += self.shutter.follow_fact(
            facts.displayed_shutter().map(shutter_to_third_stops),
            shutter_limits,
            &rules,
            ctx,
        );
        self.invalid_values +=
            self.iso
                .follow_fact(facts.displayed_iso().map(iso_to_third_stops), iso_limits, &rules, ctx);
    }

    pub(crate) fn advance(&mut self, ctx: &Ctx<'_>, out: &mut Outputs) {
        let rules = EchoRules::from_manual_exposure_layout(&ctx.config.widgets.manual_exposure_card);
        let allowed = self.site.is_open(ctx.state);
        let ranges = ctx.state.camera_facts().manual_exposure.supported_ranges();
        if !self.shutter.control.is_finger_driven() {
            self.last_sent_shutter = None;
        }
        if !self.iso.control.is_finger_driven() {
            self.last_sent_iso = None;
        }
        for third_stops in self.shutter.advance(&rules, ctx, out, allowed) {
            let Some(ranges) = ranges else {
                continue;
            };
            let next = third_stops_to_shutter(third_stops, ranges);
            if self.last_sent_shutter != Some(next) {
                self.last_sent_shutter = Some(next);
                out.actions.push(ScreenAction::ManualShutterDragged(next));
            }
        }
        for third_stops in self.iso.advance(&rules, ctx, out, allowed) {
            let Some(ranges) = ranges else {
                continue;
            };
            let next = third_stops_to_iso(third_stops, ranges);
            if self.last_sent_iso != Some(next) {
                self.last_sent_iso = Some(next);
                out.actions.push(ScreenAction::ManualIsoDragged(next));
            }
        }
    }

    pub(crate) fn draw(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        alpha_and_slide: (f32, f32),
    ) -> Result<(), WidgetError> {
        self.shutter.draw(ctx, visuals, layers, &self.site, alpha_and_slide)?;
        self.iso.draw(ctx, visuals, layers, &self.site, alpha_and_slide)
    }

    pub(crate) fn invalid_values(&self) -> u64 {
        self.invalid_values
    }
}
