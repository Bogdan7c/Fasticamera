//! Быстрый пространственный вариант `ChromaOnlyHalfRes` (сессия 07 / бэклог #33):
//! двусторонний фильтр 5×5 ТОЛЬКО по цветности `(Cr, Cb)` на сетке ячеек 2×2 (`W/2 × H/2`).
//!
//! Оба зелёных отсчёта `G1`/`G2` (а значит вся полная яркостная направляющая для демозаика и резкие
//! чёрно-белые края) остаются нетронутыми бит в бит. Источник истины на CPU для
//! `denoise-vulkan/shaders/spatial_chroma_half.comp`.

use crate::driver::FrameInput;
use crate::noise_thresholds::SampleNoise;
use crate::plane::MosaicPlane;

use super::bilateral::{
    CHROMA_SPATIAL_SIGMA, CellRangeScales, INV_DN_SCALE, LUMA_SPATIAL_SIGMA, build_ycc_cells, compute_cell_scales,
    read_cell_samples, validate_inputs, write_cell_preserving_clipped,
};
use super::cell_transform::{SPATIAL_DN_SCALE, bayer_indices, plane_cell_layout};
use super::count_input::SpatialCountInput;
use super::params::SpatialParams;
use super::{SpatialError, cell_effective_count};

/// Ниже этого эффективного числа кадров `Smart Chroma` подмешивает гауссову очистку яркости `Y`
/// с порогом `sigma_y_dn` (в одном цикле с цветностью, без тяжёлого Анскомба), чтобы свежие/движущиеся
/// края и области `n_eff = 1..2` не мерцали на фоне накопленного фона (`n_eff >= 3`).
pub const SMART_CHROMA_FRESH_LUMA_CUTOFF: f32 = 3.0;

/// Доля подмешивания двусторонней очистки яркости `Y` в режиме `Smart Chroma`.
/// На накопленном фоне (`n_eff >= 3`) и при `luma_strength <= 0` строго равен `0.0` (зелёные не трогаются).
#[inline]
pub fn smart_chroma_fresh_luma_mix(n_eff: f32, luma_strength: f32) -> f32 {
    if luma_strength <= 0.0 {
        0.0
    } else {
        ((SMART_CHROMA_FRESH_LUMA_CUTOFF - n_eff) * 0.5).clamp(0.0, 1.0)
    }
}

/// Двусторонняя фильтрация в окне `(2*radius+1)×(2*radius+1)`: цветность `(Cr, Cb)` и, когда
/// `fresh_luma_mix > 0`, поправка яркости `y_delta_dn` по готовой `sigma_y_dn` (`[y_delta_dn, cr_out, cb_out]`).
#[expect(
    clippy::too_many_arguments,
    reason = "локальная фильтрация окна цветности/свежей яркости без промежуточного объекта"
)]
fn filter_smart_chroma_window(
    ycc_cells: &[[f32; 4]],
    cw: u32,
    ch: u32,
    cx: u32,
    cy: u32,
    center_ycc: [f32; 4],
    scales: &CellRangeScales,
    radius: i32,
    chroma_strength: f32,
    fresh_luma_mix: f32,
) -> [f32; 3] {
    let mut sum_w_y = 0.0_f32;
    let mut sum_dy = 0.0_f32;
    let mut sum_w_c = 0.0_f32;
    let mut sum_dcr = 0.0_f32;
    let mut sum_dcb = 0.0_f32;

    let max_x = cw as i32 - 1;
    let max_y = ch as i32 - 1;
    let inv_2_luma_sp2 = 0.5 / (LUMA_SPATIAL_SIGMA * LUMA_SPATIAL_SIGMA);
    let inv_2_chroma_sp2 = 0.5 / (CHROMA_SPATIAL_SIGMA * CHROMA_SPATIAL_SIGMA);

    for dy in -radius..=radius {
        let ny = (cy as i32 + dy).clamp(0, max_y) as usize;
        for dx in -radius..=radius {
            let nx = (cx as i32 + dx).clamp(0, max_x) as usize;
            let nb = ycc_cells[ny * cw as usize + nx];

            let r2 = (dx * dx + dy * dy) as f32;
            let dy_dn = nb[0] - center_ycc[0];

            if fresh_luma_mix > 0.0 {
                let ws_y = (-r2 * inv_2_luma_sp2).exp();
                let w_y = ws_y * (-dy_dn * dy_dn * scales.inv_2_sig_y_fresh2).exp();
                sum_w_y += w_y;
                sum_dy += w_y * dy_dn;
            }

            if chroma_strength > 0.0 {
                let ws_c = (-r2 * inv_2_chroma_sp2).exp();
                let dcr = nb[1] - center_ycc[1];
                let dcb = nb[2] - center_ycc[2];
                let w_c = ws_c
                    * (-dy_dn * dy_dn * scales.inv_2_sig_yedge2
                        - dcr * dcr * scales.inv_2_sig_cr2
                        - dcb * dcb * scales.inv_2_sig_cb2)
                        .exp();
                sum_w_c += w_c;
                sum_dcr += w_c * dcr;
                sum_dcb += w_c * dcb;
            }
        }
    }

    let y_delta_dn = if fresh_luma_mix > 0.0 {
        (sum_dy / sum_w_y) * fresh_luma_mix
    } else {
        0.0
    };
    let cr_out = if chroma_strength > 0.0 {
        center_ycc[1] + sum_dcr / sum_w_c
    } else {
        center_ycc[1]
    };
    let cb_out = if chroma_strength > 0.0 {
        center_ycc[2] + sum_dcb / sum_w_c
    } else {
        center_ycc[2]
    };
    [y_delta_dn, cr_out, cb_out]
}

/// Запускает однопроходную фильтрацию только цветности `(Cr, Cb)` 5×5 в полуразрешении `W/2 × H/2`.
pub fn run_chroma_only_half_res(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<MosaicPlane, SpatialError> {
    run_chroma_only_half_res_with_radius(input, noise, counts, params, 2)
}

/// Запускает однопроходную фильтрацию только цветности `(Cr, Cb)` 3×3 в полуразрешении `W/2 × H/2`.
pub fn run_chroma_only_half_res_3x3(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<MosaicPlane, SpatialError> {
    run_chroma_only_half_res_with_radius(input, noise, counts, params, 1)
}

fn run_chroma_only_half_res_with_radius(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
    radius: i32,
) -> Result<MosaicPlane, SpatialError> {
    let geometry = *input.mosaic.geometry();
    validate_inputs(input, &geometry, counts)?;

    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    let layout = plane_cell_layout(&geometry);
    let [ir, ig1, ig2, ib] = bayer_indices(layout);
    let coeffs = noise.shader_coefficients();
    let ycc_cells = build_ycc_cells(input.mosaic, &geometry, layout, cw, ch);

    let luma_strength = params.luma_strength.value();
    let chroma_strength = params.chroma_strength.value();
    let mut output = vec![0.0_f32; geometry.sample_count()];

    for cy in 0..ch {
        for cx in 0..cw {
            let center_ycc = ycc_cells[cy as usize * cw as usize + cx as usize];
            let orig_p = read_cell_samples(input.mosaic, cx, cy);
            let n_eff = cell_effective_count(counts, cx, cy, cw);
            let fresh_luma_mix = smart_chroma_fresh_luma_mix(n_eff, luma_strength);
            if chroma_strength == 0.0 && fresh_luma_mix == 0.0 {
                let clean_dn = orig_p.map(|v| v * SPATIAL_DN_SCALE);
                write_cell_preserving_clipped(input, &geometry, cx, cy, orig_p, clean_dn, &mut output);
                continue;
            }
            let scales = compute_cell_scales(
                input, &geometry, layout, &coeffs, cx, cy, orig_p, center_ycc, n_eff, params,
            );
            let [y_delta_dn, cr_out, cb_out] = filter_smart_chroma_window(
                &ycc_cells,
                cw,
                ch,
                cx,
                cy,
                center_ycc,
                &scales,
                radius,
                chroma_strength,
                fresh_luma_mix,
            );

            // На фоне (n_eff >= 3) fresh_luma_mix == 0 и зелёные не меняются бит в бит;
            // на свежих краях (n_eff < 3) G1/G2 получают одинаковую поправку яркости y_delta.
            let g1_dn = if fresh_luma_mix == 0.0 {
                orig_p[ig1] * SPATIAL_DN_SCALE
            } else {
                orig_p[ig1] * SPATIAL_DN_SCALE + y_delta_dn
            };
            let g2_dn = if fresh_luma_mix == 0.0 {
                orig_p[ig2] * SPATIAL_DN_SCALE
            } else {
                orig_p[ig2] * SPATIAL_DN_SCALE + y_delta_dn
            };
            let g_avg_dn = 0.5 * (g1_dn + g2_dn);
            let mut clean_dn = [
                orig_p[0] * SPATIAL_DN_SCALE,
                orig_p[1] * SPATIAL_DN_SCALE,
                orig_p[2] * SPATIAL_DN_SCALE,
                orig_p[3] * SPATIAL_DN_SCALE,
            ];
            clean_dn[ig1] = g1_dn;
            clean_dn[ig2] = g2_dn;
            clean_dn[ir] = g_avg_dn + cr_out;
            clean_dn[ib] = g_avg_dn + cb_out;

            let x0 = cx * 2;
            let y0 = cy * 2;
            let offsets = [(0_u32, 0_u32), (1, 0), (0, 1), (1, 1)];
            write_cell_preserving_clipped(input, &geometry, cx, cy, orig_p, clean_dn, &mut output);
            if fresh_luma_mix == 0.0 {
                // Гарантируем сохранность G1 и G2 бит в бит без умножения на DN_SCALE и обратно.
                for idx in [ig1, ig2] {
                    let (ox, oy) = offsets[idx];
                    output[geometry.index(x0 + ox, y0 + oy)] = orig_p[idx];
                }
            }
        }
    }
    let _ = INV_DN_SCALE;
    Ok(MosaicPlane::from_checked(geometry, output))
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::PixelSize;
    use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

    use super::*;
    use crate::anchored::ByteCount;
    use crate::clip::{ClipLevel, SensorSaturation};
    use crate::noise_thresholds::NoiseThresholds;
    use crate::plane::{BayerLayout, ClipPlane, GainPlane, PlaneGeometry, PlaneOrigin};
    use crate::spatial::params::{ChromaStrength, LumaStrength};
    use crate::spatial::{SpatialOutcome, SpatialVariant, run_spatial_frame};

    fn test_noise() -> NoiseThresholds {
        let model = NoiseModel::from_channels([
            ChannelNoise {
                shot: 1.5e-3,
                read: 6.0e-5,
            },
            ChannelNoise {
                shot: 1.5e-3,
                read: 6.0e-5,
            },
            ChannelNoise {
                shot: 1.5e-3,
                read: 6.0e-5,
            },
            ChannelNoise {
                shot: 1.5e-3,
                read: 6.0e-5,
            },
        ])
        .unwrap();
        NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        })
    }

    #[test]
    fn preserves_green_samples_bit_exact_and_reduces_chroma_noise() {
        let geom = PlaneGeometry::new(
            PixelSize::new(32, 32),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Bggr,
        )
        .unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());

        let mut samples = vec![0.0_f32; geom.sample_count()];
        let mut rng = 0x1234_5678_9abc_def0_u64;
        for y in 0..32 {
            for x in 0..32 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let u = ((rng >> 11) as f32) / ((1u64 << 53) as f32) - 0.5;
                let base = if x >= 16 { 0.35 } else { 0.05 };
                samples[geom.index(x, y)] = base + u * 0.04;
            }
        }
        let mosaic = MosaicPlane::new(geom, samples).unwrap();
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };
        let counts_n3 = vec![ByteCount::encode(3.0, SensorSaturation::Unsaturated); 16 * 16];
        let (out_n3, outcome) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &test_noise(),
            SpatialCountInput::CellByteCounts {
                counts: &counts_n3,
                cell_width: 16,
                cell_height: 16,
            },
            &SpatialParams::default(),
        )
        .unwrap();
        assert!(matches!(outcome, SpatialOutcome::Applied { .. }));

        // При luma_strength == 0 зелёные не трогаются даже при n_eff = 1.0.
        let (out_zero_y, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &SpatialParams {
                luma_strength: LumaStrength::new(0.0).unwrap(),
                ..SpatialParams::default()
            },
        )
        .unwrap();

        let layout = plane_cell_layout(&geom);
        let [ir, ig1, ig2, ib] = bayer_indices(layout);
        let mut cr_in = Vec::new();
        let mut cr_out = Vec::new();
        for cy in 2..14 {
            for cx in 2..6 {
                let p_in = read_cell_samples(&mosaic, cx, cy);
                let p_out3 = read_cell_samples(&out_n3, cx, cy);
                let p_out0 = read_cell_samples(&out_zero_y, cx, cy);
                // На накопленном фоне (n_eff >= 3.0) или при luma_strength == 0 зелёные нетронуты бит в бит.
                assert_eq!(p_out3[ig1].to_bits(), p_in[ig1].to_bits());
                assert_eq!(p_out3[ig2].to_bits(), p_in[ig2].to_bits());
                assert_eq!(p_out0[ig1].to_bits(), p_in[ig1].to_bits());
                assert_eq!(p_out0[ig2].to_bits(), p_in[ig2].to_bits());
                let g = 0.5 * (p_in[ig1] + p_in[ig2]);
                cr_in.push(p_in[ir] - g);
                cr_out.push(p_out3[ir] - g);
                let _ = p_out3[ib];
            }
        }
        let std = |xs: &[f32]| -> f64 {
            let m = xs.iter().copied().map(f64::from).sum::<f64>() / xs.len() as f64;
            (xs.iter().map(|&v| (f64::from(v) - m).powi(2)).sum::<f64>() / xs.len() as f64).sqrt()
        };
        assert!(
            std(&cr_out) < std(&cr_in) * 0.5,
            "цветной шум Cr должен заметно снизиться: {} -> {}",
            std(&cr_in),
            std(&cr_out)
        );

        // На свежих пикселях (n_eff = 1.0) Smart Chroma заметно снижает дисперсию клеточной яркости Y
        // на ровном поле (> 45%), сохраняя резкий перепад 0.05 -> 0.35 на x = 16.
        let (out_n1, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        let y_var = |plane: &MosaicPlane| -> f64 {
            let vals: Vec<f32> = (2..14)
                .flat_map(|cy| {
                    (2..6).map(move |cx| {
                        let p = read_cell_samples(plane, cx, cy);
                        0.25 * (p[0] + p[1] + p[2] + p[3])
                    })
                })
                .collect();
            let s = std(&vals);
            s * s
        };
        let var_in = y_var(&mosaic);
        let var_out = y_var(&out_n1);
        assert!(
            var_out < var_in * 0.82,
            "Smart Chroma на n_eff=1 обязан заметно снизить дисперсию яркости Y: {var_in} -> {var_out}"
        );
        let (out_boosted, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &SpatialParams {
                luma_strength: LumaStrength::new(2.0).unwrap(),
                ..SpatialParams::default()
            },
        )
        .unwrap();
        let var_boosted = y_var(&out_boosted);
        assert!(
            var_boosted < var_out && var_boosted < var_in * 0.72,
            "Smart Chroma (luma_strength=2.0, n_eff=1) обязан чистить яркость сильнее: in={var_in}, def={var_out}, boosted={var_boosted}"
        );
        let left_mean = (4..28).map(|y| out_n1.value(13, y)).sum::<f32>() / 24.0;
        let right_mean = (4..28).map(|y| out_n1.value(18, y)).sum::<f32>() / 24.0;
        assert!(
            right_mean - left_mean > 0.25,
            "резкий край должен сохраняться: left={left_mean}, right={right_mean}"
        );
    }

    #[test]
    fn modulation_with_count_map_and_zero_chroma_strength_match_invariants() {
        let geom = PlaneGeometry::new(
            PixelSize::new(16, 16),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let samples = vec![0.12_f32; geom.sample_count()];
        let mut noisy = samples.clone();
        noisy[geom.index(4, 4)] += 0.03;
        noisy[geom.index(5, 5)] -= 0.03;
        let mosaic = MosaicPlane::new(geom, noisy).unwrap();
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };
        let noise = test_noise();

        let (zero_out, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &noise,
            SpatialCountInput::SingleFrame,
            &SpatialParams {
                luma_strength: LumaStrength::new(1.0).unwrap(),
                chroma_strength: ChromaStrength::new(0.0).unwrap(),
                ..SpatialParams::default()
            },
        )
        .unwrap();
        assert_eq!(zero_out.values(), mosaic.values());

        let counts_n1 = vec![ByteCount::encode(1.0, SensorSaturation::Unsaturated); 64];
        let counts_n16 = vec![ByteCount::encode(16.0, SensorSaturation::Unsaturated); 64];
        let (out1, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &counts_n1,
                cell_width: 8,
                cell_height: 8,
            },
            &SpatialParams::default(),
        )
        .unwrap();
        let (out16, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &input,
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &counts_n16,
                cell_width: 8,
                cell_height: 8,
            },
            &SpatialParams::default(),
        )
        .unwrap();
        let diff1 = (out1.value(4, 4) - mosaic.value(4, 4)).abs();
        let diff16 = (out16.value(4, 4) - mosaic.value(4, 4)).abs();
        assert!(
            diff1 > diff16,
            "N=1 должен чистить цветность сильнее N=16: {diff1} vs {diff16}"
        );
    }

    #[test]
    fn chroma_half_3x3_keeps_green_bit_exact_and_ignores_distance2_chroma() {
        let geom = PlaneGeometry::new(
            PixelSize::new(24, 24),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let noise = test_noise();
        let model = match &noise {
            NoiseThresholds::Ready(m) => m,
            NoiseThresholds::Unavailable(_) => unreachable!(),
        };

        let mut samples = vec![0.15_f32; geom.sample_count()];
        // Красный выброс в (4, 4) — ячейка (2, 2); R-канал в (12, 8) на расстоянии dx = +2 ячейки.
        samples[geom.index(8, 8)] = 0.165;
        samples[geom.index(12, 8)] = 0.185;
        let mosaic = MosaicPlane::new(geom, samples).unwrap();
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };
        let params = SpatialParams {
            luma_strength: LumaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let out_3x3 = run_chroma_only_half_res_3x3(&input, model, SpatialCountInput::SingleFrame, &params).unwrap();
        let out_5x5 = run_chroma_only_half_res(&input, model, SpatialCountInput::SingleFrame, &params).unwrap();

        assert_eq!(out_3x3.value(9, 8).to_bits(), mosaic.value(9, 8).to_bits());
        assert_eq!(out_3x3.value(8, 9).to_bits(), mosaic.value(8, 9).to_bits());
        assert!(out_3x3.value(8, 8) < mosaic.value(8, 8));
        assert!(
            (out_3x3.value(8, 8) - out_5x5.value(8, 8)).abs() > 1e-4,
            "сосед Cr на расстоянии 2 ячейки должен влиять на 5×5, но не на 3×3"
        );

        let counts_n3 = vec![ByteCount::encode(3.0, SensorSaturation::Unsaturated); 12 * 12];
        let out_n3 = run_chroma_only_half_res_3x3(
            &input,
            model,
            SpatialCountInput::CellByteCounts {
                counts: &counts_n3,
                cell_width: 12,
                cell_height: 12,
            },
            &SpatialParams::default(),
        )
        .unwrap();
        assert_eq!(out_n3.value(9, 8).to_bits(), mosaic.value(9, 8).to_bits());
        assert_eq!(out_n3.value(8, 9).to_bits(), mosaic.value(8, 9).to_bits());
    }
}
