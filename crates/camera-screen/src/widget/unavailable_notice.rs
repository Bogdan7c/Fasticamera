//! Надпись по центру кадра, когда видоискатель ничего живого не показывает: «Camera unavailable», если камеры нет
//! (`is_camera_unavailable()`), и «Preview paused» со второй строкой «Sharing scenes», если камера на паузе ради
//! раздачи сцен (`is_preview_paused_for_sharing()`, FR106). Один виджет на обе надписи: правило «где и как рисуется
//! уведомление кадра» живёт в одном месте.

use ui_draw::color::Opacity;
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::centered_text;

use super::Ctx;
use super::error::WidgetError;
use super::layers::{DrawLayers, Layer};
use super::text_runs::TextRuns;

pub(crate) struct UnavailableNoticeWidget;

impl UnavailableNoticeWidget {
    pub(crate) fn draw(ctx: &Ctx<'_>, layers: &mut DrawLayers, texts: &mut TextRuns) -> Result<(), WidgetError> {
        let overlay = &ctx.geometry.config().overlay;
        // Камеры нет — важнее паузы: объясняем самое тяжёлое состояние.
        if ctx.state.is_camera_unavailable() {
            return Self::draw_lines(ctx, layers, texts, &[overlay.unavailable_text.as_str()]);
        }
        if ctx.state.is_preview_paused_for_sharing() {
            let lines = [
                overlay.preview_paused_text.as_str(),
                overlay.preview_paused_reason_text.as_str(),
            ];
            return Self::draw_lines(ctx, layers, texts, &lines);
        }
        Ok(())
    }

    /// Строки блока по центру кадра, сверху вниз. Блок центрирован целиком: одна строка стоит ровно в центре, две —
    /// симметрично выше и ниже него на половину шага `notice_line_pitch_pt`.
    fn draw_lines(
        ctx: &Ctx<'_>,
        layers: &mut DrawLayers,
        texts: &mut TextRuns,
        lines: &[&str],
    ) -> Result<(), WidgetError> {
        let center = ctx.geometry.frame(ctx.state.settings().aspect).center();
        let pitch_pt = ctx.geometry.config().overlay.notice_line_pitch_pt;
        let first_line_shift_in_pitches = -((lines.len() as f64) - 1.0) / 2.0;
        for (index, line) in lines.iter().enumerate() {
            let run = texts.run(ctx, line, TextRoleKind::MenuItem)?;
            let shift_pt = (first_line_shift_in_pitches + index as f64) * pitch_pt;
            let host = Affine2::translate(ctx.px.px(center.x), ctx.px.px(center.y + shift_pt));
            layers.push(
                Layer::Content,
                centered_text(run, host, ctx.tokens.colors.text_muted, Opacity::OPAQUE),
            );
        }
        Ok(())
    }
}
