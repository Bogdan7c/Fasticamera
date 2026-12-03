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
    CHROMA_SPATIAL_SIGMA, CellRangeScales, INV_DN_SCALE, build_ycc_cells, compute_cell_scales, read_cell_samples,
    validate_inputs, write_cell_preserving_clipped,
};
use super::cell_transform::{SPATIAL_DN_SCALE, bayer_indices, plane_cell_layout};
use super::count_input::SpatialCountInput;
use super::params::SpatialParams;
use super::{SpatialError, cell_effective_count};

/// Фильтрация цветности `(Cr, Cb)` в окне `(2*radius+1)×(2*radius+1)` с защитой краёв яркости `Y`.
#[expect(
    clippy::too_many_arguments,
    reason = "локальная фильтрация окна цветности по радиусу без промежуточного объекта"
)]
fn filter_chroma_window(
    ycc_cells: &[[f32; 4]],
    cw: u32,
    ch: u32,
    cx: u32,
    cy: u32,
    center_ycc: [f32; 4],
    scales: &CellRangeScales,
    radius: i32,
) -> [f32; 2] {
    let mut sum_w_c = 0.0_f32;
    let mut sum_cr = 0.0_f32;
    let mut sum_cb = 0.0_f32;

    let max_x = cw as i32 - 1;
    let max_y = ch as i32 - 1;
    let inv_2_chroma_sp2 = 0.5 / (CHROMA_SPATIAL_SIGMA * CHROMA_SPATIAL_SIGMA);

    for dy in -radius..=radius {
        let ny = (cy as i32 + dy).clamp(0, max_y) as usize;
        for dx in -radius..=radius {
            let nx = (cx as i32 + dx).clamp(0, max_x) as usize;
            let nb = ycc_cells[ny * cw as usize + nx];

            let r2 = (dx * dx + dy * dy) as f32;
            let ws_c = (-r2 * inv_2_chroma_sp2).exp();
            let dy_dn = nb[0] - center_ycc[0];
            let dcr = nb[1] - center_ycc[1];
            let dcb = nb[2] - center_ycc[2];

            let w_c = ws_c
                * (-dy_dn * dy_dn * scales.inv_2_sig_yedge2
                    - dcr * dcr * scales.inv_2_sig_cr2
                    - dcb * dcb * scales.inv_2_sig_cb2)
                    .exp();

            sum_w_c += w_c;
            sum_cr += w_c * nb[1];
            sum_cb += w_c * nb[2];
        }
    }

    [sum_cr / sum_w_c, sum_cb / sum_w_c]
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

    let chroma_strength = params.chroma_strength.value();
    let mut output = vec![0.0_f32; geometry.sample_count()];

    for cy in 0..ch {
        for cx in 0..cw {
            let center_ycc = ycc_cells[cy as usize * cw as usize + cx as usize];
            let orig_p = read_cell_samples(input.mosaic, cx, cy);
            if chroma_strength == 0.0 {
                let clean_dn = orig_p.map(|v| v * SPATIAL_DN_SCALE);
                write_cell_preserving_clipped(input, &geometry, cx, cy, orig_p, clean_dn, &mut output);
                continue;
            }
            let n_eff = cell_effective_count(counts, cx, cy, cw);
            let scales = compute_cell_scales(
                input, &geometry, layout, &coeffs, cx, cy, orig_p, center_ycc, n_eff, params,
            );
            let [cr_out, cb_out] = filter_chroma_window(&ycc_cells, cw, ch, cx, cy, center_ycc, &scales, radius);

            // Яркость ячеек G1 и G2 остаётся нетронутой: восстанавливаем только R' = G_avg + Cr' и B' = G_avg + Cb'.
            let g_avg_dn = 0.5 * (orig_p[ig1] + orig_p[ig2]) * SPATIAL_DN_SCALE;
            let mut clean_dn = [
                orig_p[0] * SPATIAL_DN_SCALE,
                orig_p[1] * SPATIAL_DN_SCALE,
                orig_p[2] * SPATIAL_DN_SCALE,
                orig_p[3] * SPATIAL_DN_SCALE,
            ];
            clean_dn[ir] = g_avg_dn + cr_out;
            clean_dn[ib] = g_avg_dn + cb_out;

            let x0 = cx * 2;
            let y0 = cy * 2;
            let offsets = [(0_u32, 0_u32), (1, 0), (0, 1), (1, 1)];
            write_cell_preserving_clipped(input, &geometry, cx, cy, orig_p, clean_dn, &mut output);
            // Гарантируем сохранность G1 и G2 бит в бит без умножения на DN_SCALE и обратно.
            for idx in [ig1, ig2] {
                let (ox, oy) = offsets[idx];
                output[geometry.index(x0 + ox, y0 + oy)] = orig_p[idx];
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
        let (out, outcome) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &test_noise(),
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        assert!(matches!(outcome, SpatialOutcome::Applied { .. }));

        let layout = plane_cell_layout(&geom);
        let [ir, ig1, ig2, ib] = bayer_indices(layout);
        let mut cr_in = Vec::new();
        let mut cr_out = Vec::new();
        for cy in 2..14 {
            for cx in 2..6 {
                let p_in = read_cell_samples(&mosaic, cx, cy);
                let p_out = read_cell_samples(&out, cx, cy);
                // Зелёные отсчёты нетронуты бит в бит.
                assert_eq!(p_out[ig1].to_bits(), p_in[ig1].to_bits());
                assert_eq!(p_out[ig2].to_bits(), p_in[ig2].to_bits());
                let g = 0.5 * (p_in[ig1] + p_in[ig2]);
                cr_in.push(p_in[ir] - g);
                cr_out.push(p_out[ir] - g);
                let _ = p_out[ib];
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
        let params = SpatialParams::default();
        let out_3x3 = run_chroma_only_half_res_3x3(&input, model, SpatialCountInput::SingleFrame, &params).unwrap();
        let out_5x5 = run_chroma_only_half_res(&input, model, SpatialCountInput::SingleFrame, &params).unwrap();

        assert_eq!(out_3x3.value(9, 8).to_bits(), mosaic.value(9, 8).to_bits());
        assert_eq!(out_3x3.value(8, 9).to_bits(), mosaic.value(8, 9).to_bits());
        assert!(out_3x3.value(8, 8) < mosaic.value(8, 8));
        assert!(
            (out_3x3.value(8, 8) - out_5x5.value(8, 8)).abs() > 1e-4,
            "сосед Cr на расстоянии 2 ячейки должен влиять на 5×5, но не на 3×3"
        );
    }
}
