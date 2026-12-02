//! Однопроходный направленный демозаик Hamilton–Adams (5×5, с гладким весом градиента).
//!
//! Источник идеи: J. F. Hamilton Jr., J. E. Adams Jr., US5629734A / US5652621A (срок действия
//! патентов истёк в 2015–2016 гг.).
//!
//! Вместо жёсткого переключения `if d_h < d_v` используется гладкий квадратичный вес
//! `(d_v² + ε) / (d_h² + d_v² + 2ε)`: это убирает 1-битные скачки направления из-за округления FMA
//! на GPU (урок Adreno 740 из сессии 16a) и смягчает ступеньки на диагональных краях. Все
//! обращения для цветоразностной интерполяции R/B укладываются в одно окно 5×5 вокруг `(x, y)`.

use super::super::planes::mirror_index;
use crate::cfa::{BayerPattern, RgbChannel};
use crate::image::{LinearCameraRgb, WhiteBalancedMosaic, space};

/// Малая добавка к квадрату градиента (исключает `0 / 0` на ровном поле и сохраняет `0.5` при равенстве).
pub(super) const GRADIENT_EPSILON: f32 = 1e-12;

/// Читает отсчёт мозаики с зеркальным отражением координат (без повтора края, сохраняет CFA-чётность).
#[inline]
pub(super) fn sample_mirrored(mosaic: &WhiteBalancedMosaic, x: i32, y: i32) -> f32 {
    let size = mosaic.size();
    let cx = mirror_index(x as isize, size.width as usize) as u32;
    let cy = mirror_index(y as isize, size.height as usize) as u32;
    mosaic.sample(cx, cy)
}

/// Грубая оценка зелёного в R/B-узле `(px, py)` как среднее 4 крестовых соседей (все в окне 5×5).
#[inline]
fn green_cross(mosaic: &WhiteBalancedMosaic, px: i32, py: i32) -> f32 {
    0.25 * (sample_mirrored(mosaic, px - 1, py)
        + sample_mirrored(mosaic, px + 1, py)
        + sample_mirrored(mosaic, px, py - 1)
        + sample_mirrored(mosaic, px, py + 1))
}

/// Направленный зелёный в пикселе `(x, y)` по окну 5×5 (Hamilton–Adams с гладким весом).
///
/// Общий с [`super::half_res_guided`] — там он задаёт полную яркостную направляющую `G_full`.
pub(super) fn directional_green_at(mosaic: &WhiteBalancedMosaic, pattern: BayerPattern, x: i32, y: i32) -> f32 {
    let centre = sample_mirrored(mosaic, x, y);
    if pattern.channel_at(x as u32, y as u32) == RgbChannel::Green {
        return centre;
    }

    let l1 = sample_mirrored(mosaic, x - 1, y);
    let r1 = sample_mirrored(mosaic, x + 1, y);
    let l2 = sample_mirrored(mosaic, x - 2, y);
    let r2 = sample_mirrored(mosaic, x + 2, y);

    let u1 = sample_mirrored(mosaic, x, y - 1);
    let d1 = sample_mirrored(mosaic, x, y + 1);
    let u2 = sample_mirrored(mosaic, x, y - 2);
    let d2 = sample_mirrored(mosaic, x, y + 2);

    let lap_h = 2.0 * centre - l2 - r2;
    let lap_v = 2.0 * centre - u2 - d2;

    let g_h = 0.5 * (l1 + r1) + 0.25 * lap_h;
    let g_v = 0.5 * (u1 + d1) + 0.25 * lap_v;

    let d_h = (l1 - r1).abs() + lap_h.abs();
    let d_v = (u1 - d1).abs() + lap_v.abs();

    let d_h2 = d_h * d_h;
    let d_v2 = d_v * d_v;
    let w_h = (d_v2 + GRADIENT_EPSILON) / (d_h2 + d_v2 + 2.0 * GRADIENT_EPSILON);
    w_h * g_h + (1.0 - w_h) * g_v
}

/// Восстанавливает `[R, G, B]` в пикселе `(x, y)` по окну 5×5.
fn hamilton_adams_at(mosaic: &WhiteBalancedMosaic, pattern: BayerPattern, x: i32, y: i32) -> [f32; 3] {
    let centre = sample_mirrored(mosaic, x, y);
    let channel = pattern.channel_at(x as u32, y as u32);
    let g = directional_green_at(mosaic, pattern, x, y);

    match channel {
        RgbChannel::Green => {
            let l1 = sample_mirrored(mosaic, x - 1, y);
            let r1 = sample_mirrored(mosaic, x + 1, y);
            let u1 = sample_mirrored(mosaic, x, y - 1);
            let d1 = sample_mirrored(mosaic, x, y + 1);
            let c_h = g + 0.5 * ((l1 - green_cross(mosaic, x - 1, y)) + (r1 - green_cross(mosaic, x + 1, y)));
            let c_v = g + 0.5 * ((u1 - green_cross(mosaic, x, y - 1)) + (d1 - green_cross(mosaic, x, y + 1)));
            if pattern.row_has_red(y as u32) {
                [c_h, g, c_v]
            } else {
                [c_v, g, c_h]
            }
        }
        RgbChannel::Red | RgbChannel::Blue => {
            let nw = sample_mirrored(mosaic, x - 1, y - 1);
            let se = sample_mirrored(mosaic, x + 1, y + 1);
            let ne = sample_mirrored(mosaic, x + 1, y - 1);
            let sw = sample_mirrored(mosaic, x - 1, y + 1);

            let g_nw = green_cross(mosaic, x - 1, y - 1);
            let g_se = green_cross(mosaic, x + 1, y + 1);
            let g_ne = green_cross(mosaic, x + 1, y - 1);
            let g_sw = green_cross(mosaic, x - 1, y + 1);

            let c_nw = nw - g_nw;
            let c_se = se - g_se;
            let c_ne = ne - g_ne;
            let c_sw = sw - g_sw;

            let d_1 = (nw - se).abs() + (2.0 * g - g_nw - g_se).abs();
            let d_2 = (ne - sw).abs() + (2.0 * g - g_ne - g_sw).abs();
            let d_1_sq = d_1 * d_1;
            let d_2_sq = d_2 * d_2;
            let w_1 = (d_2_sq + GRADIENT_EPSILON) / (d_1_sq + d_2_sq + 2.0 * GRADIENT_EPSILON);
            let opp = g + w_1 * 0.5 * (c_nw + c_se) + (1.0 - w_1) * 0.5 * (c_ne + c_sw);

            if channel == RgbChannel::Red {
                [centre, g, opp]
            } else {
                [opp, g, centre]
            }
        }
    }
}

/// Однопроходный демозаик Hamilton–Adams (5×5).
pub(super) fn demosaic_hamilton_adams(mosaic: &WhiteBalancedMosaic) -> LinearCameraRgb {
    let size = mosaic.size();
    let pattern = mosaic.pattern();
    let mut pixels = Vec::with_capacity(size.pixel_count() as usize);
    for y in 0..size.height as i32 {
        for x in 0..size.width as i32 {
            pixels.push(hamilton_adams_at(mosaic, pattern, x, y));
        }
    }
    LinearCameraRgb::from_stage_output(size, pixels, space::CameraRgb)
}
