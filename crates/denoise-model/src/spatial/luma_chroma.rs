//! Кандидат 2 пространственного слоя: разномасштабный `LumaChroma`.
//!
//! # Архитектура алгоритма
//! 1. **Понижение в четверть разрешения (`qw × qh`)**: ячейки Bayer 2×2 переводятся в обратимое
//!    пространство `(Y, Cr, Cb, Dg)` в единицах DN (`× 1024`), усредняются блоками 2×2 с зажимом
//!    края при нечётном числе ячеек `(cw, ch)`; в 4-м канале хранится среднее эффективное число
//!    кадров `n_eff`.
//! 2. **Двусторонний фильтр цветности 5×5 в четверти разрешения**: при `chroma_strength > 0`
//!    фильтрует `(Cr, Cb)` с гауссовым пространственным весом (`σ_s = 1.5`) и совместным
//!    порогом по `(Y, Cr, Cb)` на основе модели шума и карты виньетирования представительной
//!    ячейки `(min(2*qx, cw-1), min(2*qy, ch-1))`, с множителем `0.5 = 1 / sqrt(4)` от усреднения
//!    четырёх ячеек; при `chroma_strength == 0` копирует четверть разрешения без изменений.
//! 3. **Реконструкция в полном разрешении ячеек (`cw × ch`)**:
//!    - Цветность `(Cr, Cb)` переносится из очищенной четверти разрешения билинейным окном 2×2
//!      с joint-весом по яркости `Y` (уважает края яркости).
//!    - Яркость `Y` и зелёный дисбаланс `Dg` сглаживаются лёгким 3×3 двусторонним фильтром по
//!      ячейкам (нечётное преобразование Анскомба для `Y`, чётная разность для `Dg`; при
//!      `luma_strength == 0` остаются нетронутыми).
//!    - Обратное преобразование `ycc_to_cell` переводит ячейку обратно в плоскость; обрезанные
//!      отсчёты (`orig >= clip`) сохраняются бит-в-бит.

use crate::driver::FrameInput;
use crate::noise_thresholds::{SampleNoise, ShaderChannelNoise};
use crate::plane::{BayerLayout, GainPlane, MosaicPlane, PlaneGeometry};

use super::cell_transform::{
    CellYccNoise, SPATIAL_DN_SCALE, cell_to_ycc, cell_ycc_noise_dn, odd_anscombe, plane_cell_layout, ycc_to_cell,
};
use super::count_input::SpatialCountInput;
use super::params::{SpatialParams, count_noise_scale, shadow_multiplier};
use super::{SpatialError, cell_effective_count};

/// Пространственная дисперсия гауссиана 5×5 в четверти разрешения (`1.5² = 2.25`).
const CHROMA_SPATIAL_VAR: f32 = 2.25;
/// Нижняя граница знаменателя экспоненты для защиты от деления на ноль при нулевом шуме.
const MIN_RANGE_DENOM: f32 = 1e-4;
/// Минимальный порог суммы весов при яркость-направленном апсемпле цветности.
const MIN_UPSAMPLE_WEIGHT_SUM: f32 = 1e-20;

/// Один тексель четверти разрешения: `(Y_dn, Cr_dn, Cb_dn, n_eff_mean)`.
#[derive(Debug, Clone, Copy)]
struct QuarterTexel {
    y: f32,
    cr: f32,
    cb: f32,
    n_eff: f32,
}

/// Размеры сетки ячеек и четверти разрешения.
#[derive(Debug, Clone, Copy)]
struct LumaChromaGrid {
    width: u32,
    cw: u32,
    ch: u32,
    qw: u32,
    qh: u32,
}

/// Выполнить кандидат 2 (`LumaChroma`) на CPU.
pub(crate) fn run_luma_chroma(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<MosaicPlane, SpatialError> {
    let geometry = *input.mosaic.geometry();
    let width = geometry.width();
    let height = geometry.height();
    let cw = width / 2;
    let ch = height / 2;
    let grid = LumaChromaGrid {
        width,
        cw,
        ch,
        qw: cw.div_ceil(2),
        qh: ch.div_ceil(2),
    };
    let layout = plane_cell_layout(&geometry);
    let coeffs = cell_shader_coefficients(&geometry, noise);

    let q_ycc = downsample_quarter_grid(input, counts, layout, grid);
    let q_chroma_clean = filter_quarter_chroma(&q_ycc, input.gains, coeffs, layout, params, grid);
    let out_values = reconstruct_full_cells(input, counts, &q_chroma_clean, coeffs, layout, params, grid);
    Ok(MosaicPlane::from_checked(geometry, out_values))
}

/// Коэффициенты шума в порядке позиций ячейки `(0,0), (1,0), (0,1), (1,1)` относительно угла плоскости.
fn cell_shader_coefficients(geometry: &PlaneGeometry, noise: &SampleNoise) -> [ShaderChannelNoise; 4] {
    let raw = noise.shader_coefficients();
    [
        raw[geometry.quad_position(0, 0).index()],
        raw[geometry.quad_position(1, 0).index()],
        raw[geometry.quad_position(0, 1).index()],
        raw[geometry.quad_position(1, 1).index()],
    ]
}

#[inline]
fn read_cell_samples(mosaic: &MosaicPlane, cx: u32, cy: u32) -> [f32; 4] {
    let x0 = cx * 2;
    let y0 = cy * 2;
    [
        mosaic.value(x0, y0),
        mosaic.value(x0 + 1, y0),
        mosaic.value(x0, y0 + 1),
        mosaic.value(x0 + 1, y0 + 1),
    ]
}

#[inline]
fn read_cell_gains(gains: &GainPlane, cx: u32, cy: u32) -> [f32; 4] {
    let x0 = cx * 2;
    let y0 = cy * 2;
    [
        gains.gain(x0, y0).value() as f32,
        gains.gain(x0 + 1, y0).value() as f32,
        gains.gain(x0, y0 + 1).value() as f32,
        gains.gain(x0 + 1, y0 + 1).value() as f32,
    ]
}

/// Проход 1: усреднение блоков 2×2 ячеек в четверть разрешения `(Y, Cr, Cb, n_eff)`.
fn downsample_quarter_grid(
    input: &FrameInput<'_>,
    counts: SpatialCountInput<'_>,
    layout: BayerLayout,
    grid: LumaChromaGrid,
) -> Vec<QuarterTexel> {
    let mut out = Vec::with_capacity((grid.qw * grid.qh) as usize);
    for qy in 0..grid.qh {
        for qx in 0..grid.qw {
            let mut sum_y = 0.0_f32;
            let mut sum_cr = 0.0_f32;
            let mut sum_cb = 0.0_f32;
            let mut sum_n = 0.0_f32;
            for dy in 0..2 {
                let cy = (qy * 2 + dy).min(grid.ch - 1);
                for dx in 0..2 {
                    let cx = (qx * 2 + dx).min(grid.cw - 1);
                    let p_dn = read_cell_samples(input.mosaic, cx, cy).map(|v| v * SPATIAL_DN_SCALE);
                    let ycc = cell_to_ycc(layout, p_dn);
                    let n_eff = cell_effective_count(counts, cx, cy, grid.cw);
                    sum_y += ycc[0];
                    sum_cr += ycc[1];
                    sum_cb += ycc[2];
                    sum_n += n_eff;
                }
            }
            out.push(QuarterTexel {
                y: 0.25 * sum_y,
                cr: 0.25 * sum_cr,
                cb: 0.25 * sum_cb,
                n_eff: 0.25 * sum_n,
            });
        }
    }
    out
}

/// Проход 2: 5×5 совместный двусторонний фильтр цветности `(Cr, Cb)` в четверти разрешения.
fn filter_quarter_chroma(
    q_ycc: &[QuarterTexel],
    gains: &GainPlane,
    coeffs: [ShaderChannelNoise; 4],
    layout: BayerLayout,
    params: &SpatialParams,
    grid: LumaChromaGrid,
) -> Vec<QuarterTexel> {
    let chroma_strength = params.chroma_strength.value();
    if chroma_strength == 0.0 {
        return q_ycc.to_vec();
    }

    let shadow_boost = params.shadow_boost.multiplier();
    let shadow_level = params.shadow_level.fraction_of_white();
    let detail_preserve = params.detail_preserve.value();
    let fresh_boost = params.fresh_boost.value();
    let inv_dn = 1.0 / SPATIAL_DN_SCALE;

    let mut out = Vec::with_capacity(q_ycc.len());
    for qy in 0..grid.qh {
        for qx in 0..grid.qw {
            let c = q_ycc[(qy * grid.qw + qx) as usize];
            let rep_cx = (qx * 2).min(grid.cw - 1);
            let rep_cy = (qy * 2).min(grid.ch - 1);
            let cell_gains = read_cell_gains(gains, rep_cx, rep_cy);
            let cns = cell_ycc_noise_dn(layout, [c.y; 4], cell_gains, coeffs);
            let sigma_scale = count_noise_scale(c.n_eff, fresh_boost)
                * shadow_multiplier(c.y.abs() * inv_dn, shadow_boost, shadow_level);

            // Множитель 0.5 отражает падение СКО шума вдвое (1 / sqrt(4)) при усреднении 4 ячеек.
            let sy = (0.5 * cns.sigma_y_dn * sigma_scale * 2.0) / detail_preserve;
            let denom_y = (2.0 * sy * sy).max(MIN_RANGE_DENOM);
            let scr = 0.5 * cns.sigma_cr_dn * sigma_scale * chroma_strength;
            let denom_cr = (2.0 * scr * scr).max(MIN_RANGE_DENOM);
            let scb = 0.5 * cns.sigma_cb_dn * sigma_scale * chroma_strength;
            let denom_cb = (2.0 * scb * scb).max(MIN_RANGE_DENOM);

            let mut sum_w = 0.0_f32;
            let mut sum_cr = 0.0_f32;
            let mut sum_cb = 0.0_f32;
            for dy in -2_i32..=2 {
                let ny = (qy as i32 + dy).clamp(0, grid.qh as i32 - 1) as u32;
                for dx in -2_i32..=2 {
                    let nx = (qx as i32 + dx).clamp(0, grid.qw as i32 - 1) as u32;
                    let n = q_ycc[(ny * grid.qw + nx) as usize];
                    let dist2 = (dx * dx + dy * dy) as f32;
                    let w_spatial = (-0.5 * dist2 / CHROMA_SPATIAL_VAR).exp();
                    let dy_val = n.y - c.y;
                    let dcr = n.cr - c.cr;
                    let dcb = n.cb - c.cb;
                    let range_arg = (dy_val * dy_val) / denom_y + (dcr * dcr) / denom_cr + (dcb * dcb) / denom_cb;
                    let w = w_spatial * (-range_arg).exp();
                    sum_w += w;
                    sum_cr += w * n.cr;
                    sum_cb += w * n.cb;
                }
            }
            out.push(QuarterTexel {
                y: c.y,
                cr: sum_cr / sum_w,
                cb: sum_cb / sum_w,
                n_eff: c.n_eff,
            });
        }
    }
    out
}

/// Апсемпл цветности `(Cr, Cb)` из четверти разрешения с совместным весом по яркости `Y`.
#[allow(clippy::too_many_arguments, reason = "вспомогательная функция прохода 3")]
fn upsample_chroma_for_cell(
    cx: u32,
    cy: u32,
    orig_ycc: [f32; 4],
    q_chroma: &[QuarterTexel],
    cns: &CellYccNoise,
    scale_c: f32,
    params: &SpatialParams,
    grid: LumaChromaGrid,
) -> (f32, f32) {
    if params.chroma_strength.value() == 0.0 {
        return (orig_ycc[1], orig_ycc[2]);
    }
    let qx_pos = (cx as f32 - 0.5) * 0.5;
    let qy_pos = (cy as f32 - 0.5) * 0.5;
    let base_qx = qx_pos.floor() as i32;
    let base_qy = qy_pos.floor() as i32;
    let fx = qx_pos - base_qx as f32;
    let fy = qy_pos - base_qy as f32;

    let sy_up = (cns.sigma_y_dn * scale_c * 2.0) / params.detail_preserve.value();
    let denom_y_up = (2.0 * sy_up * sy_up).max(MIN_RANGE_DENOM);

    let mut sum_w = 0.0_f32;
    let mut sum_cr = 0.0_f32;
    let mut sum_cb = 0.0_f32;
    for oy in 0..2_i32 {
        let wy = if oy == 0 { 1.0 - fy } else { fy };
        let sy = (base_qy + oy).clamp(0, grid.qh as i32 - 1) as u32;
        for ox in 0..2_i32 {
            let wx = if ox == 0 { 1.0 - fx } else { fx };
            let sx = (base_qx + ox).clamp(0, grid.qw as i32 - 1) as u32;
            let qn = q_chroma[(sy * grid.qw + sx) as usize];
            let dy_up = qn.y - orig_ycc[0];
            let w = wx * wy * (-(dy_up * dy_up) / denom_y_up).exp();
            sum_w += w;
            sum_cr += w * qn.cr;
            sum_cb += w * qn.cb;
        }
    }

    if sum_w > MIN_UPSAMPLE_WEIGHT_SUM {
        (sum_cr / sum_w, sum_cb / sum_w)
    } else {
        (orig_ycc[1], orig_ycc[2])
    }
}

/// Лёгкий 3×3 двусторонний фильтр по ячейкам для яркости `Y` (Анскомб) и `Dg`.
#[allow(clippy::too_many_arguments, reason = "вспомогательная функция прохода 3")]
fn filter_cell_luma_and_dg(
    mosaic: &MosaicPlane,
    layout: BayerLayout,
    cx: u32,
    cy: u32,
    orig_ycc: [f32; 4],
    cns: &CellYccNoise,
    scale_c: f32,
    params: &SpatialParams,
    grid: LumaChromaGrid,
) -> (f32, f32) {
    let luma_strength = params.luma_strength.value();
    if luma_strength == 0.0 {
        return (orig_ycc[0], orig_ycc[3]);
    }
    let detail_preserve = params.detail_preserve.value();
    let ans_c = odd_anscombe(orig_ycc[0], cns.a_y_dn, cns.b_y_dn);
    let sigma_ans = ((luma_strength * scale_c) / detail_preserve).max(MIN_RANGE_DENOM);
    let inv_2_sigma_ans2 = 0.5 / (sigma_ans * sigma_ans);
    let sdg = (cns.sigma_dg_dn * scale_c * luma_strength) / detail_preserve;
    let denom_dg = (2.0 * sdg * sdg).max(MIN_RANGE_DENOM);

    let mut sum_wy = 0.0_f32;
    let mut sum_y = 0.0_f32;
    let mut sum_wdg = 0.0_f32;
    let mut sum_dg = 0.0_f32;

    for dy in -1_i32..=1 {
        let wy = if dy == 0 { 2.0_f32 } else { 1.0_f32 };
        let ny = (cy as i32 + dy).clamp(0, grid.ch as i32 - 1) as u32;
        for dx in -1_i32..=1 {
            let wx = if dx == 0 { 2.0_f32 } else { 1.0_f32 };
            let w_sp = (wx * wy) * 0.0625;
            let nx = (cx as i32 + dx).clamp(0, grid.cw as i32 - 1) as u32;

            let n_ycc = if dx == 0 && dy == 0 {
                orig_ycc
            } else {
                let np_dn = read_cell_samples(mosaic, nx, ny).map(|v| v * SPATIAL_DN_SCALE);
                cell_to_ycc(layout, np_dn)
            };

            let ans_n = odd_anscombe(n_ycc[0], cns.a_y_dn, cns.b_y_dn);
            let d_ans = ans_n - ans_c;
            let w_y = w_sp * (-(d_ans * d_ans) * inv_2_sigma_ans2).exp();

            let d_dg = n_ycc[3] - orig_ycc[3];
            let w_dg = w_sp * (-(d_dg * d_dg) / denom_dg).exp();

            sum_wy += w_y;
            sum_y += w_y * n_ycc[0];
            sum_wdg += w_dg;
            sum_dg += w_dg * n_ycc[3];
        }
    }

    (sum_y / sum_wy, sum_dg / sum_wdg)
}

/// Проход 3: реконструкция всех ячеек с сохранением обрезанных отсчётов бит-в-бит.
fn reconstruct_full_cells(
    input: &FrameInput<'_>,
    counts: SpatialCountInput<'_>,
    q_chroma: &[QuarterTexel],
    coeffs: [ShaderChannelNoise; 4],
    layout: BayerLayout,
    params: &SpatialParams,
    grid: LumaChromaGrid,
) -> Vec<f32> {
    let shadow_boost = params.shadow_boost.multiplier();
    let shadow_level = params.shadow_level.fraction_of_white();
    let fresh_boost = params.fresh_boost.value();
    let inv_dn = 1.0 / SPATIAL_DN_SCALE;

    let mut out = vec![0.0_f32; input.mosaic.geometry().sample_count()];
    for cy in 0..grid.ch {
        for cx in 0..grid.cw {
            let orig_p = read_cell_samples(input.mosaic, cx, cy);
            let p_dn = orig_p.map(|v| v * SPATIAL_DN_SCALE);
            let orig_ycc = cell_to_ycc(layout, p_dn);
            let cell_gains = read_cell_gains(input.gains, cx, cy);
            let cns = cell_ycc_noise_dn(layout, p_dn, cell_gains, coeffs);
            let n_eff_c = cell_effective_count(counts, cx, cy, grid.cw);
            let scale_c = count_noise_scale(n_eff_c, fresh_boost)
                * shadow_multiplier(orig_ycc[0].abs() * inv_dn, shadow_boost, shadow_level);

            let (cr_clean, cb_clean) =
                upsample_chroma_for_cell(cx, cy, orig_ycc, q_chroma, &cns, scale_c, params, grid);
            let (y_clean, dg_clean) =
                filter_cell_luma_and_dg(input.mosaic, layout, cx, cy, orig_ycc, &cns, scale_c, params, grid);

            let clean_p = ycc_to_cell(layout, [y_clean, cr_clean, cb_clean, dg_clean]).map(|v| v * inv_dn);

            let x0 = cx * 2;
            let y0 = cy * 2;
            let row0 = (y0 * grid.width + x0) as usize;
            let row1 = ((y0 + 1) * grid.width + x0) as usize;
            let clip_level = input.clip.level(x0, y0).level();

            out[row0] = if orig_p[0] >= clip_level { orig_p[0] } else { clean_p[0] };
            out[row0 + 1] = if orig_p[1] >= clip_level { orig_p[1] } else { clean_p[1] };
            out[row1] = if orig_p[2] >= clip_level { orig_p[2] } else { clean_p[2] };
            out[row1 + 1] = if orig_p[3] >= clip_level { orig_p[3] } else { clean_p[3] };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::PixelSize;
    use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

    use crate::clip::ClipLevel;
    use crate::noise_thresholds::NoiseThresholds;
    use crate::plane::{ClipPlane, GainPlane, PlaneOrigin};

    use super::super::{
        ChromaStrength, LumaStrength, SpatialBypassReason, SpatialOutcome, SpatialVariant, run_spatial_frame,
    };
    use super::*;

    fn test_noise() -> NoiseThresholds {
        let model = NoiseModel::from_channels([
            ChannelNoise {
                shot: 1.0e-3,
                read: 4.0e-5,
            },
            ChannelNoise {
                shot: 1.1e-3,
                read: 4.5e-5,
            },
            ChannelNoise {
                shot: 0.9e-3,
                read: 3.5e-5,
            },
            ChannelNoise {
                shot: 1.2e-3,
                read: 5.0e-5,
            },
        ])
        .unwrap();
        NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        })
    }

    fn make_plane(width: u32, height: u32, layout: BayerLayout, mut f: impl FnMut(u32, u32) -> f32) -> MosaicPlane {
        let geom = PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
        let mut vals = Vec::with_capacity(geom.sample_count());
        for y in 0..height {
            for x in 0..width {
                vals.push(f(x, y));
            }
        }
        MosaicPlane::new(geom, vals).unwrap()
    }

    #[test]
    fn smooth_zero_mean_noise_reduces_variance_without_bias_near_black() {
        let width = 18_u32;
        let height = 14_u32;
        let geom = PlaneGeometry::new(
            PixelSize::new(width, height),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let mut seed = 12345_u64;
        let mosaic = make_plane(width, height, BayerLayout::Rggb, |x, y| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let u = ((seed >> 32) as f32) / (u32::MAX as f32) - 0.5;
            // Чередующийся около нуля шум с выраженной цветной компонентой.
            let chroma_sign = if (x + y) % 2 == 0 { 1.0 } else { -1.0 };
            0.02 * u + 0.015 * chroma_sign * u
        });
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };
        let (out, outcome) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        assert!(matches!(outcome, SpatialOutcome::Applied { .. }));

        let in_var: f32 = mosaic.values().iter().map(|v| v * v).sum::<f32>() / mosaic.values().len() as f32;
        let out_var: f32 = out.values().iter().map(|v| v * v).sum::<f32>() / out.values().len() as f32;
        assert!(
            out_var < in_var * 0.6,
            "шум должен подавиться: in_var={in_var}, out_var={out_var}"
        );
        let out_mean: f32 = out.values().iter().sum::<f32>() / out.values().len() as f32;
        let in_mean: f32 = mosaic.values().iter().sum::<f32>() / mosaic.values().len() as f32;
        assert!(
            (out_mean - in_mean).abs() < 1e-3,
            "без смещения чёрного: {out_mean} vs {in_mean}"
        );
    }

    #[test]
    fn clipped_samples_are_preserved_bit_exact_and_zero_knobs_match_expected() {
        let width = 10_u32;
        let height = 10_u32;
        let geom = PlaneGeometry::new(
            PixelSize::new(width, height),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Bggr,
        )
        .unwrap();
        let mut vals = vec![0.1_f32; geom.sample_count()];
        vals[0] = 1.25;
        vals[width as usize + 1] = 1.0;
        let mosaic = MosaicPlane::new(geom, vals.clone()).unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };

        let (out, _) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        assert_eq!(out.values()[0].to_bits(), 1.25_f32.to_bits());
        assert_eq!(out.values()[width as usize + 1].to_bits(), 1.0_f32.to_bits());

        let zero_params = SpatialParams {
            luma_strength: LumaStrength::new(0.0).unwrap(),
            chroma_strength: ChromaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let (bypassed, outcome) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &zero_params,
        )
        .unwrap();
        assert_eq!(outcome, SpatialOutcome::Bypassed(SpatialBypassReason::ZeroStrength));
        assert_eq!(bypassed.values(), mosaic.values());
    }

    #[test]
    fn isolated_luma_or_chroma_only_and_count_map_scaling_work_as_expected() {
        let width = 16_u32;
        let height = 16_u32;
        let geom = PlaneGeometry::new(
            PixelSize::new(width, height),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let mut seed = 777_u64;
        let mosaic = make_plane(width, height, BayerLayout::Rggb, |_, _| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let u = ((seed >> 32) as f32) / (u32::MAX as f32) - 0.5;
            0.2 + 0.015 * u
        });
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };
        let th = test_noise();

        // Только цветность: (Y, Dg) каждой ячейки не меняются.
        let chroma_only = SpatialParams {
            luma_strength: LumaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let (out_c, _) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &th,
            SpatialCountInput::SingleFrame,
            &chroma_only,
        )
        .unwrap();
        for cy in 0..height / 2 {
            for cx in 0..width / 2 {
                let ycc_in = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&mosaic, cx, cy));
                let ycc_out = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&out_c, cx, cy));
                assert!((ycc_in[0] - ycc_out[0]).abs() < 1e-5);
                assert!((ycc_in[3] - ycc_out[3]).abs() < 1e-5);
            }
        }

        // Только яркость: (Cr, Cb) каждой ячейки не меняются.
        let luma_only = SpatialParams {
            chroma_strength: ChromaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let (out_l, _) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &th,
            SpatialCountInput::SingleFrame,
            &luma_only,
        )
        .unwrap();
        for cy in 0..height / 2 {
            for cx in 0..width / 2 {
                let ycc_in = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&mosaic, cx, cy));
                let ycc_out = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&out_l, cx, cy));
                assert!((ycc_in[1] - ycc_out[1]).abs() < 1e-5);
                assert!((ycc_in[2] - ycc_out[2]).abs() < 1e-5);
            }
        }

        // Накопленный кадр (N = 16) сглаживается слабее одиночного (N = 1).
        let (out_single, _) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &th,
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        let cw = width / 2;
        let ch = height / 2;
        let counts_bytes =
            vec![crate::anchored::ByteCount::encode(16.0, crate::SensorSaturation::Unsaturated); (cw * ch) as usize];
        let (out_acc, outcome_acc) = run_spatial_frame(
            SpatialVariant::LumaChroma,
            &input,
            &th,
            SpatialCountInput::CellByteCounts {
                counts: &counts_bytes,
                cell_width: cw,
                cell_height: ch,
            },
            &SpatialParams::default(),
        )
        .unwrap();
        assert_eq!(
            outcome_acc,
            SpatialOutcome::Applied {
                count_source: super::super::SpatialCountKind::AccumulationMap
            }
        );
        let diff_single: f32 = out_single
            .values()
            .iter()
            .zip(mosaic.values())
            .map(|(a, b)| (a - b).abs())
            .sum();
        let diff_acc: f32 = out_acc
            .values()
            .iter()
            .zip(mosaic.values())
            .map(|(a, b)| (a - b).abs())
            .sum();
        assert!(
            diff_acc < diff_single,
            "N=16 должен менять картинку меньше N=1: {diff_acc} vs {diff_single}"
        );
    }
}
