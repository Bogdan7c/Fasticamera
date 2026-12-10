//! Рамка записи QuickTake поверх превью фото: затемнение вне окна `16:9` (решение владельца F1).
//!
//! QuickTake стартует из `PHOTO`: превью остаётся кадром фото (`4:3` или `1:1`, без скачка зума), а файл получит
//! только центральное окно `16:9` этого кадра. Чтобы человек видел, что попадёт в ролик, всё вне окна плавно
//! затемняется. Окно считается формулой `video_contract::file_window_in_photo_frame` — той же, по которой render
//! выбирает, из какого куска кадра кодер пишет файл, поэтому маска и файл не расходятся.
//!
//! Появление и уход — линейная рампа по времени (а не по числу кадров: 60 и 120 Гц дают одно и то же), её
//! длительность и глубина затемнения — в `OverlayLayout`. Уход начинается с той непрозрачности, до которой маска
//! успела дойти, поэтому короткий тап не даёт скачка.

use shell_contract::clock::MonotonicNanos;
use ui_core::geometry::Rect;
use ui_draw::color::{DisplayColor, Opacity};
use video_contract::ShortAxisWindow;

use super::super::error::WidgetError;
use super::super::layers::{DrawLayers, Layer};
use super::super::{Ctx, rect_item};
use crate::widgets_config::OverlayLayout;

/// К чему рампа сейчас идёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RampTarget {
    /// Маска появляется (QuickTake идёт).
    Shown,
    /// Маска уходит (QuickTake не идёт).
    Hidden,
}

/// Состояние рампы: откуда и когда она пошла к цели.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ramp {
    target: RampTarget,
    /// Доля полной глубины (`0..=1`) в момент `changed_at`.
    level_at_change: f32,
    /// Когда рампа пошла к текущей цели; `None` — рампа ещё не запускалась (маска скрыта).
    changed_at: Option<MonotonicNanos>,
}

impl Default for Ramp {
    fn default() -> Self {
        Self {
            target: RampTarget::Hidden,
            level_at_change: 0.0,
            changed_at: None,
        }
    }
}

impl Ramp {
    /// Доля полной глубины (`0..=1`) в момент `now`: линейно от `level_at_change` к цели за `ramp_ms`.
    fn level_at(&self, ramp_ms: f64, now: MonotonicNanos) -> f32 {
        let Some(changed_at) = self.changed_at else {
            return 0.0;
        };
        let elapsed_ms = (now.as_nanos() - changed_at.as_nanos()) as f64 / 1e6;
        let travelled = (elapsed_ms.max(0.0) / ramp_ms) as f32;
        match self.target {
            RampTarget::Shown => (self.level_at_change + travelled).min(1.0),
            RampTarget::Hidden => (self.level_at_change - travelled).max(0.0),
        }
    }
}

/// Рамка QuickTake: хранит только рампу, окно берёт из соотношения сторон фото на экране.
#[derive(Debug, Default)]
pub(crate) struct QuickTakeFrameWidget {
    ramp: Ramp,
}

impl QuickTakeFrameWidget {
    /// Кадр: цель рампы следует за QuickTake. Смена цели запоминает достигнутую долю, чтобы не было скачка.
    pub(crate) fn advance(&mut self, ctx: &Ctx<'_>) {
        let target = if ctx.state.video().quicktake().is_active() {
            RampTarget::Shown
        } else {
            RampTarget::Hidden
        };
        if target == self.ramp.target {
            return;
        }
        let overlay = &ctx.geometry.config().overlay;
        self.ramp = Ramp {
            target,
            level_at_change: self.ramp.level_at(overlay.quicktake_mask_ramp_ms, ctx.now),
            changed_at: Some(ctx.now),
        };
    }

    /// Текущая непрозрачность затемнения (`0..=peak`); `0` — рисовать нечего.
    pub(crate) fn dim_opacity(&self, overlay: &OverlayLayout, now: MonotonicNanos) -> f32 {
        self.ramp.level_at(overlay.quicktake_mask_ramp_ms, now) * overlay.quicktake_mask_peak_alpha
    }

    pub(crate) fn draw(&self, ctx: &Ctx<'_>, layers: &mut DrawLayers) -> Result<(), WidgetError> {
        // Окно есть только у кадров уже `16:9` (`4:3`, `1:1`): у самого `16:9` затемнять нечего.
        let Some(window) = ctx.state.settings().aspect.quicktake_source_frame().file_window() else {
            return Ok(());
        };
        let overlay = &ctx.geometry.config().overlay;
        let dim = self.dim_opacity(overlay, ctx.now);
        if dim <= 0.0 {
            return Ok(());
        }
        let opacity = Opacity::new(dim.clamp(0.0, 1.0))
            .map_err(|_| WidgetError::Inconsistent("затемнение рамки QuickTake вне 0..1".to_owned()))?;
        let frame = ctx.geometry.frame(ctx.state.settings().aspect);
        for bar in outside_window_bars(frame, window) {
            layers.push(
                Layer::FrameOverlay,
                rect_item(bar, DisplayColor::BLACK, opacity, ctx.px),
            );
        }
        Ok(())
    }
}

/// Две полосы кадра `frame` вне окна `window`. Окно занимает всю длинную сторону кадра, значит полосы лежат по его
/// короткой стороне: на портретном экране (кадр выше, чем шире) — слева и справа, иначе — сверху и снизу.
pub(crate) fn outside_window_bars(frame: Rect, window: ShortAxisWindow) -> [Rect; 2] {
    let (width, height) = (frame.size.width, frame.size.height);
    if height >= width {
        let start = width * f64::from(window.start);
        let end = width * f64::from(window.end());
        [
            Rect::from_xywh(frame.min_x(), frame.min_y(), start, height),
            Rect::from_xywh(frame.min_x() + end, frame.min_y(), width - end, height),
        ]
    } else {
        let start = height * f64::from(window.start);
        let end = height * f64::from(window.end());
        [
            Rect::from_xywh(frame.min_x(), frame.min_y(), width, start),
            Rect::from_xywh(frame.min_x(), frame.min_y() + end, width, height - end),
        ]
    }
}

#[cfg(test)]
#[path = "quicktake_frame_tests.rs"]
mod tests;
