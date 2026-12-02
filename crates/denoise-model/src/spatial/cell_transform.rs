//! Обратимое преобразование ячейки Bayer 2×2 `(p00, p10, p01, p11) ↔ (Y, Cr, Cb, Dg)`
//! для всех четырёх раскладок, расчёт шума в пространстве ячеек и нечётное преобразование Анскомба.
//!
//! Двойник GLSL в `denoise-vulkan/shaders/spatial_common.glsl`.

use crate::noise_thresholds::ShaderChannelNoise;
use crate::plane::{BayerLayout, PlaneGeometry};

/// Масштаб хранения в DN (тот же, что в опорной памяти `05c`).
pub const SPATIAL_DN_SCALE: f32 = 1024.0;

/// Индексы `[R, G1, G2, B]` внутри ячейки `[0=(0,0), 1=(1,0), 2=(0,1), 3=(1,1)]`.
/// Инвариант: зеркало таблицы раскладок `BayerLayout::colour_of`.
#[inline]
pub const fn bayer_indices(layout: BayerLayout) -> [usize; 4] {
    match layout {
        BayerLayout::Rggb => [0, 1, 2, 3],
        BayerLayout::Grbg => [1, 0, 3, 2],
        BayerLayout::Gbrg => [2, 3, 0, 1],
        BayerLayout::Bggr => [3, 2, 1, 0],
    }
}

/// Эффективная раскладка ячеек с учётом сдвига `origin` плоскости в буфере.
#[inline]
pub fn plane_cell_layout(geometry: &PlaneGeometry) -> BayerLayout {
    let odd_x = (geometry.origin().left & 1) != 0;
    let odd_y = (geometry.origin().top & 1) != 0;
    let mut layout = geometry.layout();
    if odd_x {
        layout = match layout {
            BayerLayout::Rggb => BayerLayout::Grbg,
            BayerLayout::Grbg => BayerLayout::Rggb,
            BayerLayout::Gbrg => BayerLayout::Bggr,
            BayerLayout::Bggr => BayerLayout::Gbrg,
        };
    }
    if odd_y {
        layout = match layout {
            BayerLayout::Rggb => BayerLayout::Gbrg,
            BayerLayout::Gbrg => BayerLayout::Rggb,
            BayerLayout::Grbg => BayerLayout::Bggr,
            BayerLayout::Bggr => BayerLayout::Grbg,
        };
    }
    layout
}

/// Прямое обратимое преобразование ячейки 2×2 `[p00, p10, p01, p11] → [Y, Cr, Cb, Dg]`.
#[inline]
pub fn cell_to_ycc(layout: BayerLayout, p: [f32; 4]) -> [f32; 4] {
    let [ir, ig1, ig2, ib] = bayer_indices(layout);
    let r = p[ir];
    let g1 = p[ig1];
    let g2 = p[ig2];
    let b = p[ib];
    let g = 0.5 * (g1 + g2);
    let dg = 0.5 * (g1 - g2);
    let y = 0.25 * (r + g1 + g2 + b);
    let cr = r - g;
    let cb = b - g;
    [y, cr, cb, dg]
}

/// Обратное преобразование `[Y, Cr, Cb, Dg] → [p00, p10, p01, p11]`.
#[inline]
pub fn ycc_to_cell(layout: BayerLayout, ycc: [f32; 4]) -> [f32; 4] {
    let [y, cr, cb, dg] = ycc;
    let g = y - 0.25 * (cr + cb);
    let r = g + cr;
    let b = g + cb;
    let g1 = g + dg;
    let g2 = g - dg;
    let [ir, ig1, ig2, ib] = bayer_indices(layout);
    let mut out = [0.0_f32; 4];
    out[ir] = r;
    out[ig1] = g1;
    out[ig2] = g2;
    out[ib] = b;
    out
}

/// Нечётное обобщённое преобразование Анскомба с выравниванием дисперсии к ~1.
/// Сохраняет строгую нечётную симметрию `odd_anscombe(-y) == -odd_anscombe(y)` около чёрного!
#[inline]
pub fn odd_anscombe(y_dn: f32, a_dn: f32, b_dn: f32) -> f32 {
    if a_dn <= 1e-12 {
        return y_dn / b_dn.max(1e-12).sqrt();
    }
    let c = 0.375 * a_dn * a_dn + b_dn;
    let t = (2.0 / a_dn) * ((a_dn * y_dn.abs() + c).sqrt() - c.sqrt());
    y_dn.signum() * t
}

/// Параметры шума одной ячейки 2×2 в пространстве `(Y, Cr, Cb, Dg)` в единицах DN.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellYccNoise {
    /// Дробовой коэффициент `a_y` в `Var(Y_dn) = a_y * |Y_dn| + b_y`.
    pub a_y_dn: f32,
    /// Шум чтения `b_y` в `Var(Y_dn)`.
    pub b_y_dn: f32,
    /// Корень дисперсии `Y_dn` (в DN).
    pub sigma_y_dn: f32,
    /// Корень дисперсии `Cr_dn` (в DN).
    pub sigma_cr_dn: f32,
    /// Корень дисперсии `Cb_dn` (в DN).
    pub sigma_cb_dn: f32,
    /// Корень дисперсии `Dg_dn` (в DN).
    pub sigma_dg_dn: f32,
}

/// Оценка шума ячейки 2×2 в `(Y, Cr, Cb, Dg)` в единицах DN по 4 значениям плоскости в DN,
/// усилениям `gains` (`s * wb`) и коэффициентам модели шума `(S, O)` в порядке позиций ячейки.
#[inline]
pub fn cell_ycc_noise_dn(
    layout: BayerLayout,
    p_dn: [f32; 4],
    gains: [f32; 4],
    coeffs: [ShaderChannelNoise; 4],
) -> CellYccNoise {
    let mut a = [0.0_f32; 4];
    let mut b = [0.0_f32; 4];
    let mut var = [0.0_f32; 4];
    for i in 0..4 {
        let g = gains[i];
        a[i] = SPATIAL_DN_SCALE * g * coeffs[i].shot;
        b[i] = SPATIAL_DN_SCALE * SPATIAL_DN_SCALE * g * g * coeffs[i].read;
        var[i] = a[i] * p_dn[i].abs() + b[i];
    }
    let [ir, ig1, ig2, ib] = bayer_indices(layout);
    let a_y_dn = 0.0625 * (a[0] + a[1] + a[2] + a[3]);
    let b_y_dn = 0.0625 * (b[0] + b[1] + b[2] + b[3]);
    let sigma_y_dn = (0.0625 * (var[0] + var[1] + var[2] + var[3])).max(1e-12).sqrt();
    let var_g_mean = 0.25 * (var[ig1] + var[ig2]);
    let sigma_cr_dn = (var[ir] + var_g_mean).max(1e-12).sqrt();
    let sigma_cb_dn = (var[ib] + var_g_mean).max(1e-12).sqrt();
    let sigma_dg_dn = var_g_mean.max(1e-12).sqrt();
    CellYccNoise {
        a_y_dn,
        b_y_dn,
        sigma_y_dn,
        sigma_cr_dn,
        sigma_cb_dn,
        sigma_dg_dn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_transform_roundtrips_exactly_including_negative_values_for_all_layouts() {
        let samples = [-12.5_f32, 0.25, 108.75, 950.125];
        for layout in [
            BayerLayout::Rggb,
            BayerLayout::Grbg,
            BayerLayout::Gbrg,
            BayerLayout::Bggr,
        ] {
            let ycc = cell_to_ycc(layout, samples);
            let back = ycc_to_cell(layout, ycc);
            for i in 0..4 {
                assert!(
                    (samples[i] - back[i]).abs() < 1e-4,
                    "{layout:?} idx {i}: {} vs {}",
                    samples[i],
                    back[i]
                );
            }
        }
    }

    #[test]
    fn odd_anscombe_is_strictly_odd_symmetric_and_handles_zero_shot() {
        for &y in &[0.001_f32, 0.5, 12.0, 500.0] {
            let pos = odd_anscombe(y, 0.5, 4.0);
            let neg = odd_anscombe(-y, 0.5, 4.0);
            assert!((pos + neg).abs() < 1e-6, "y={y}: {pos} vs {neg}");
        }
        assert_eq!(odd_anscombe(0.0, 0.5, 4.0), 0.0);
        assert!((odd_anscombe(8.0, 0.0, 4.0) - 4.0).abs() < 1e-6);
    }
}
