//! Составной контейнер виджетов видеорежима и QuickTake (сессия 10).

pub(crate) mod assistant_slot;
pub(crate) mod format_popover;
pub(crate) mod quicktake_frame;
pub(crate) mod quicktake_track;
pub(crate) mod recording_controls;
pub(crate) mod shutter_presets;
pub(crate) mod top_bar;

use ui_core::gesture::GestureEvent;
use ui_core::id::NodeId;

use super::error::WidgetError;
use super::intent::ScreenGesture;
use super::kit::SceneKit;
use super::layers::{DrawLayers, VisualIndex};
use super::text_runs::TextRuns;
use super::{Ctx, Outputs};
use assistant_slot::AssistantOverlaySlot;
use format_popover::VideoFormatPopoverWidget;
use quicktake_frame::QuickTakeFrameWidget;
use quicktake_track::QuickTakeTrackWidget;
use recording_controls::VideoRecordingControlsWidget;
use top_bar::VideoTopBarWidget;

/// Все специфичные виджеты видеорежима и QuickTake внутри `photo_root`.
pub(crate) struct VideoWidgets {
    top_bar: VideoTopBarWidget,
    format_popover: VideoFormatPopoverWidget,
    recording_controls: VideoRecordingControlsWidget,
    quicktake_track: QuickTakeTrackWidget,
    /// Затемнение вне окна `16:9` при QuickTake из `PHOTO` (рисуется поверх кадра, под интерфейсом).
    quicktake_frame: QuickTakeFrameWidget,
}

impl VideoWidgets {
    pub(crate) fn build(kit: &mut SceneKit, ctx: &Ctx<'_>, parent: NodeId) -> Result<Self, WidgetError> {
        Ok(Self {
            top_bar: VideoTopBarWidget::build(kit, ctx, parent)?,
            format_popover: VideoFormatPopoverWidget::build(kit, ctx, parent)?,
            recording_controls: VideoRecordingControlsWidget::build(kit, ctx, parent)?,
            quicktake_track: QuickTakeTrackWidget::default(),
            quicktake_frame: QuickTakeFrameWidget::default(),
        })
    }

    pub(crate) fn handle_gesture(
        &mut self,
        event: &GestureEvent<ScreenGesture>,
        out: &mut Outputs,
    ) -> Result<bool, WidgetError> {
        Ok(self.top_bar.handle_gesture(event, out)?
            || self.format_popover.handle_gesture(event, out)?
            || self.recording_controls.handle_gesture(event, out)?)
    }

    pub(crate) fn sync(&mut self, kit: &mut SceneKit, ctx: &Ctx<'_>) -> Result<(), WidgetError> {
        self.top_bar.sync(kit, ctx)?;
        self.format_popover.sync(kit, ctx)?;
        self.recording_controls.sync(kit, ctx)?;
        self.quicktake_track.sync(kit, ctx)?;
        Ok(())
    }

    pub(crate) fn advance(&mut self, ctx: &Ctx<'_>) {
        self.format_popover.advance(ctx);
        self.quicktake_frame.advance(ctx);
    }

    /// Элементы поверх видоискателя (верхний бар, слот `VA6`, дорожка и боковые кнопки записи).
    pub(crate) fn draw_chrome(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        self.quicktake_frame.draw(ctx, layers)?;
        AssistantOverlaySlot::draw(ctx, layers, texts)?;
        self.top_bar.draw(ctx, visuals, layers, texts)?;
        self.quicktake_track.draw(ctx, layers)?;
        self.recording_controls.draw(ctx, visuals, layers)?;
        Ok(())
    }

    /// Поповер формата рисуется поверх кадра и chrome (на уровне панелей).
    pub(crate) fn draw_popover(
        &self,
        ctx: &Ctx<'_>,
        visuals: &VisualIndex,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
    ) -> Result<(), WidgetError> {
        self.format_popover.draw(ctx, visuals, layers, texts)
    }
}
