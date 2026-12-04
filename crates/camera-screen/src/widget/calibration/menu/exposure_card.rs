//! Карточка «Выдержка + ISO» в разделе калибровки (сессия 08e): общая с `PHOTO`, на материале раздела.
//!
//! Содержимое полностью общее ([`ManualExposureCardWidget`] в [`ManualExposureCardSite::section`]): две
//! логарифмические шкалы выдержки и ISO в долях стопа, индивидуальные кнопки `Auto` для каждой оси,
//! живой бейдж режима (`AUTO / S / ISO / M`) и «×». Закрывается кнопкой «×», свайпом вниз по карточке
//! или тапом по завесе; стекло и проявление общие через [`CardMorph`].

use ui_core::geometry::Rect;
use ui_core::gesture::GestureEvent;
use ui_core::id::NodeId;

use super::card_morph::{CardMorph, ContentLook, FollowEffect};
use crate::calibration::SectionCard;
use crate::widget::calibration::host::RootHost;
use crate::widget::calibration::space::SectionSpace;
use crate::widget::error::WidgetError;
use crate::widget::geometry::ScreenGeometry;
use crate::widget::intent::ScreenGesture;
use crate::widget::kit::SceneKit;
use crate::widget::layers::{DrawLayers, VisualIndex};
use crate::widget::manual_exposure_card::ManualExposureCardWidget;
use crate::widget::manual_exposure_card_site::ManualExposureCardSite;
use crate::widget::text_runs::TextRuns;
use crate::widget::{Ctx, Outputs};

/// Карточка ручной выдержки и ISO в разделе калибровки.
pub(super) struct SectionExposureCard {
    content: ManualExposureCardWidget,
    morph: CardMorph,
}

impl SectionExposureCard {
    pub(super) fn build(
        kit: &mut SceneKit,
        ctx: &Ctx<'_>,
        (eye, space): (&ScreenGeometry, &SectionSpace),
        root: NodeId,
    ) -> Result<Self, WidgetError> {
        let content = ManualExposureCardWidget::build(kit, ctx, root, ManualExposureCardSite::section(eye, space))?;
        Ok(Self {
            content,
            morph: CardMorph::new(eye.manual_exposure_card()),
        })
    }

    /// Рамка карточки в системе корня.
    pub(super) fn rect(&self) -> Rect {
        self.morph.rect()
    }

    /// Видна ли карточка (открыта, открывается или растворяется).
    pub(super) fn is_visible(&self, ctx: &Ctx<'_>) -> bool {
        self.morph.is_visible(ctx)
    }

    /// Событие жеста карточки. `false` — событие не её.
    pub(super) fn handle_gesture(
        &mut self,
        kit: &SceneKit,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        self.content.handle_gesture(kit, event, out)
    }

    pub(super) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        let wanted = ctx.state.calibration().card() == SectionCard::ManualExposure;
        let effect = self.morph.follow(ctx, wanted)?;
        // Шкалы следуют за фактами всегда; касания включаются, только пока карточка открыта.
        self.content.sync(kit, ctx, effect == FollowEffect::Open)
    }

    pub(super) fn advance(&mut self, ctx: &Ctx<'_>, out: &mut Outputs) {
        self.morph.advance(ctx);
        self.content.advance(ctx, out);
    }

    /// Сколько значений шкал не стали выдержкой/ISO (диагностика).
    pub(super) fn invalid_values(&self) -> u64 {
        self.content.invalid_values()
    }

    pub(super) fn draw(
        &self,
        ctx: &Ctx<'_>,
        (visuals, host): (&VisualIndex, &RootHost),
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        let Some(ContentLook { alpha, slide_px }) = self.morph.draw_glass(ctx, host, layers)? else {
            return Ok(());
        };
        self.content.draw(ctx, visuals, layers, texts, (alpha, slide_px))
    }
}
