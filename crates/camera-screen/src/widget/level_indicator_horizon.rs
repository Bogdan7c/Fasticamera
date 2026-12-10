//! Уровень в режиме «VIDEO + Horizon»: линия показывает КАДР ФАЙЛА, а не наклон телефона.
//!
//! Превью в Horizon — «окно в мир»: кадр файла контр-вращён, и его рамка на экране повёрнута ПО ЧАСОВОЙ на
//! `counter_rotation`. Линия «параллельна рамке файла» — значит повёрнута на тот же угол; остаточный завал `ψ`
//! (горизонт в файле наклонён ПРОТИВ часовой на `ψ`) отклоняет её на `−ψ`. Итог: экранный угол линии по часовой
//! = `counter_rotation − ψ` ([`HorizonLevelReading::line_angle_clockwise_rad`]); знаки доказаны тестом на геометрии
//! (`level_indicator_horizon_tests`).
//!
//! Три вида (подтверждённое состояние — после дебаунса, `level_horizon.rs`):
//! * `Level` — сплошная линия `focus_yellow` («ровно»);
//! * `AtLimit` — сплошная линия `warning_red` (стабилизатор упёрся в предел, линия показывает остаток); не мигает;
//! * `NoReference` — разорванная линия `text_muted` по рамке файла и подпись: горизонт запрошен, а вертикали нет.
//!   Это НЕ «ровно» и не «горизонт включён».

use ui_core::geometry::Rect;
use ui_draw::color::{DisplayColor, Opacity};
use ui_draw::draw_list::DrawItem;
use ui_draw::transform::Affine2;
use ui_kit::tokens::TextRoleKind;
use ui_kit::view::centered_text;

use super::error::WidgetError;
use super::layers::{DrawLayers, Layer};
use super::text_runs::TextRuns;
use super::{Ctx, rect_item};
use crate::level_horizon::{HorizonLevelReading, HorizonLevelStatus};

pub(crate) struct HorizonLevelIndicator;

impl HorizonLevelIndicator {
    /// Рисует индикатор по последним фактам; без фактов (рендер не прислал) — ничего.
    pub(crate) fn draw(ctx: &Ctx<'_>, layers: &mut DrawLayers, texts: &mut TextRuns) -> Result<(), WidgetError> {
        let Some(reading) = ctx.state.video().horizon_level().reading() else {
            return Ok(());
        };
        let center = ctx.geometry.frame(ctx.state.settings().aspect).center();
        let center_px = (ctx.px.px(center.x), ctx.px.px(center.y));
        let transform = line_transform(&reading, center_px);
        let overlay = &ctx.geometry.config().overlay;
        let half_length = overlay.level_length_pt * 0.5;
        let half_thickness = overlay.level_thickness_pt * 0.5;
        match reading.status {
            HorizonLevelStatus::Level => {
                let line = Rect::from_xywh(
                    -half_length,
                    -half_thickness,
                    overlay.level_length_pt,
                    overlay.level_thickness_pt,
                );
                push_segment(ctx, layers, line, ctx.tokens.colors.focus_yellow, transform)
            }
            HorizonLevelStatus::AtLimit => {
                let line = Rect::from_xywh(
                    -half_length,
                    -half_thickness,
                    overlay.level_length_pt,
                    overlay.level_thickness_pt,
                );
                push_segment(ctx, layers, line, ctx.tokens.colors.warning_red, transform)
            }
            HorizonLevelStatus::NoReference => {
                // Два коротких отрезка по концам: линия «разорвана», на «ровно» не похоже.
                let segment_length = overlay.level_length_pt * overlay.level_no_reference_segment_fraction;
                let muted = ctx.tokens.colors.text_muted;
                let left = Rect::from_xywh(
                    -half_length,
                    -half_thickness,
                    segment_length,
                    overlay.level_thickness_pt,
                );
                let right = Rect::from_xywh(
                    half_length - segment_length,
                    -half_thickness,
                    segment_length,
                    overlay.level_thickness_pt,
                );
                push_segment(ctx, layers, left, muted, transform)?;
                push_segment(ctx, layers, right, muted, transform)?;
                // Честная метка под линией (без поворота: читается как обычный текст).
                let run = texts.run(ctx, &overlay.level_no_reference_text, TextRoleKind::MenuItem)?;
                let host = Affine2::translate(
                    center_px.0,
                    center_px.1 + ctx.px.px(overlay.level_no_reference_text_offset_pt),
                );
                layers.push(Layer::FrameOverlay, centered_text(run, host, muted, Opacity::OPAQUE));
                Ok(())
            }
        }
    }
}

/// Преобразование линии: нарисована в начале координат, повёрнута на экранный угол по часовой и унесена в центр.
pub(crate) fn line_transform(reading: &HorizonLevelReading, center_px: (f32, f32)) -> Affine2 {
    Affine2::rotate(reading.line_angle_clockwise_rad()).then(Affine2::translate(center_px.0, center_px.1))
}

/// Кладёт один прямоугольник (отрезок линии) в слой кадра с общим поворотом. `segment` задан в координатах линии
/// (начало — её центр, x вдоль линии), `transform` — общий поворот и перенос линии на экран.
fn push_segment(
    ctx: &Ctx<'_>,
    layers: &mut DrawLayers,
    segment: Rect,
    color: DisplayColor,
    transform: Affine2,
) -> Result<(), WidgetError> {
    let DrawItem::Shape(mut shape) = rect_item(segment, color, Opacity::OPAQUE, ctx.px) else {
        return Err(WidgetError::Inconsistent("линия уровня не фигура".to_owned()));
    };
    // Фигура рисуется вокруг своего начала координат: сначала уносим её на место внутри линии (центр отрезка),
    // затем общий поворот и перенос линии в центр кадра.
    let segment_center = segment.center();
    shape.transform = Affine2::translate(ctx.px.px(segment_center.x), ctx.px.px(segment_center.y)).then(transform);
    layers.push(Layer::FrameOverlay, DrawItem::Shape(shape));
    Ok(())
}
