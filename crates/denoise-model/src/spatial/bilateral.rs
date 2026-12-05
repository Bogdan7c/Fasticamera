//! Кандидат 3 пространственного слоя: однопроходный совместный двусторонний фильтр 5×5
//! в пространстве ячеек `(Y, Cr, Cb, Dg)` в единицах DN.
//!
//! Источник истины на CPU для `denoise-vulkan/shaders/spatial_bilateral.comp`.
//! В отличие от многомасштабных кандидатов, выполняется за один проход и не требует
//! промежуточных буферов на GPU (`intermediate_bytes() == 0`).

use crate::driver::FrameInput;
use crate::memory::{FramePart, GeometryMismatch};
use crate::noise_thresholds::{SampleNoise, ShaderChannelNoise};
use crate::plane::{BayerLayout, MosaicPlane, PlaneGeometry};

use super::cell_transform::{
    SPATIAL_DN_SCALE, cell_to_ycc, cell_ycc_noise_dn, odd_anscombe, plane_cell_layout, ycc_to_cell,
};
use super::count_input::SpatialCountInput;
use super::params::{SpatialParams, count_noise_scale, shadow_multiplier};
use super::{SpatialError, cell_effective_count};

/// Обратный масштаб DN для перевода результата и яркости обратно в единицы плоскости.
pub(super) const INV_DN_SCALE: f32 = 1.0 / SPATIAL_DN_SCALE;
/// Порог защиты от деления на ноль при вычислении обратных дисперсий `1 / (2σ²)`.
const MIN_SIGMA_DN: f32 = 1e-4;
/// Пространственная σ (в ячейках 2×2) для яркости `Y` и разности зелёных `Dg`.
pub(super) const LUMA_SPATIAL_SIGMA: f32 = 1.2;
/// Пространственная σ (в ячейках 2×2) для цветности `(Cr, Cb)`.
pub(super) const CHROMA_SPATIAL_SIGMA: f32 = 1.8;

/// Предвычисленные обратные удвоенные дисперсии для одного центра фильтрации (ячейки 2×2).
pub(super) struct CellRangeScales {
    pub(super) ans_center: f32,
    pub(super) inv_2_sig_ans2: f32,
    pub(super) inv_2_sig_dg2: f32,
    pub(super) inv_2_sig_yedge2: f32,
    pub(super) inv_2_sig_y_fresh2: f32,
    pub(super) inv_2_sig_cr2: f32,
    pub(super) inv_2_sig_cb2: f32,
    pub(super) a_y_dn: f32,
    pub(super) b_y_dn: f32,
}

/// Выполнить однопроходный двусторонний фильтр 5×5 по ячейкам 2×2 на CPU.
pub fn run_bilateral(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<MosaicPlane, SpatialError> {
    run_bilateral_with_radius(input, noise, counts, params, 2)
}

/// Выполнить однопроходный двусторонний фильтр 3×3 по ячейкам 2×2 на CPU (радиус 1 ячейка).
pub fn run_bilateral_3x3(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<MosaicPlane, SpatialError> {
    run_bilateral_with_radius(input, noise, counts, params, 1)
}

fn run_bilateral_with_radius(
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
            let scales = compute_cell_scales(
                input, &geometry, layout, &coeffs, cx, cy, orig_p, center_ycc, n_eff, params,
            );

            let filtered = filter_cell_window(&ycc_cells, cw, ch, cx, cy, center_ycc, &scales, radius);

            let y_out = if luma_strength == 0.0 {
                center_ycc[0]
            } else {
                filtered[0]
            };
            let cr_out = if chroma_strength == 0.0 {
                center_ycc[1]
            } else {
                filtered[1]
            };
            let cb_out = if chroma_strength == 0.0 {
                center_ycc[2]
            } else {
                filtered[2]
            };
            let dg_out = if luma_strength == 0.0 {
                center_ycc[3]
            } else {
                filtered[3]
            };

            let clean_p = ycc_to_cell(layout, [y_out, cr_out, cb_out, dg_out]);
            write_cell_preserving_clipped(input, &geometry, cx, cy, orig_p, clean_p, &mut output);
        }
    }

    Ok(MosaicPlane::from_checked(geometry, output))
}

pub(super) fn validate_inputs(
    input: &FrameInput<'_>,
    geometry: &PlaneGeometry,
    counts: SpatialCountInput<'_>,
) -> Result<(), SpatialError> {
    if input.gains.geometry() != geometry {
        return Err(SpatialError::Geometry(GeometryMismatch { part: FramePart::Gains }));
    }
    if input.clip.geometry() != geometry {
        return Err(SpatialError::Geometry(GeometryMismatch { part: FramePart::Clip }));
    }
    if !geometry.width().is_multiple_of(2) || !geometry.height().is_multiple_of(2) {
        return Err(SpatialError::OddPlaneExtent {
            width: geometry.width(),
            height: geometry.height(),
        });
    }
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    if let SpatialCountInput::CellByteCounts {
        counts: bytes,
        cell_width,
        cell_height,
    } = counts
        && (cell_width != cw || cell_height != ch || bytes.len() != (cw as usize * ch as usize))
    {
        return Err(SpatialError::CountMapMismatch {
            expected_w: cw,
            expected_h: ch,
            actual_w: cell_width,
            actual_h: cell_height,
            actual_len: bytes.len(),
        });
    }
    Ok(())
}

/// Перевести все ячейки 2×2 мозаики в пространство `(Y, Cr, Cb, Dg)` в единицах DN (`× 1024`).
pub(super) fn build_ycc_cells(
    mosaic: &MosaicPlane,
    geometry: &PlaneGeometry,
    layout: BayerLayout,
    cw: u32,
    ch: u32,
) -> Vec<[f32; 4]> {
    let mut cells = Vec::with_capacity(cw as usize * ch as usize);
    let _ = geometry;
    for cy in 0..ch {
        for cx in 0..cw {
            let p = read_cell_samples(mosaic, cx, cy);
            let p_dn = [
                p[0] * SPATIAL_DN_SCALE,
                p[1] * SPATIAL_DN_SCALE,
                p[2] * SPATIAL_DN_SCALE,
                p[3] * SPATIAL_DN_SCALE,
            ];
            cells.push(cell_to_ycc(layout, p_dn));
        }
    }
    cells
}

#[inline]
pub(super) fn read_cell_samples(mosaic: &MosaicPlane, cx: u32, cy: u32) -> [f32; 4] {
    let x0 = cx * 2;
    let y0 = cy * 2;
    [
        mosaic.value(x0, y0),
        mosaic.value(x0 + 1, y0),
        mosaic.value(x0, y0 + 1),
        mosaic.value(x0 + 1, y0 + 1),
    ]
}

/// Вычислить адаптивные пороги диапазонного ядра для ячейки `(cx, cy)` по модели шума,
/// локальному счёту накопления `n_eff` и яркости `|Y|` (теневой множитель без сдвига чёрного).
#[expect(
    clippy::too_many_arguments,
    reason = "локальный расчёт шумовых масштабов одной ячейки без дублирования ссылок"
)]
pub(super) fn compute_cell_scales(
    input: &FrameInput<'_>,
    geometry: &PlaneGeometry,
    layout: BayerLayout,
    coeffs: &[ShaderChannelNoise; 4],
    cx: u32,
    cy: u32,
    orig_p: [f32; 4],
    center_ycc: [f32; 4],
    n_eff: f32,
    params: &SpatialParams,
) -> CellRangeScales {
    let x0 = cx * 2;
    let y0 = cy * 2;
    let p_dn = [
        orig_p[0] * SPATIAL_DN_SCALE,
        orig_p[1] * SPATIAL_DN_SCALE,
        orig_p[2] * SPATIAL_DN_SCALE,
        orig_p[3] * SPATIAL_DN_SCALE,
    ];
    let gains = [
        input.gains.gain(x0, y0).value() as f32,
        input.gains.gain(x0 + 1, y0).value() as f32,
        input.gains.gain(x0, y0 + 1).value() as f32,
        input.gains.gain(x0 + 1, y0 + 1).value() as f32,
    ];
    let cell_coeffs = [
        coeffs[geometry.quad_position(x0, y0).index()],
        coeffs[geometry.quad_position(x0 + 1, y0).index()],
        coeffs[geometry.quad_position(x0, y0 + 1).index()],
        coeffs[geometry.quad_position(x0 + 1, y0 + 1).index()],
    ];
    let cns = cell_ycc_noise_dn(layout, p_dn, gains, cell_coeffs);

    let luma_strength = params.luma_strength.value();
    let chroma_strength = params.chroma_strength.value();
    let detail_preserve = params.detail_preserve.value();
    let scale = count_noise_scale(n_eff, params.fresh_boost.value())
        * shadow_multiplier(
            center_ycc[0].abs() * INV_DN_SCALE,
            params.shadow_boost.multiplier(),
            params.shadow_level.fraction_of_white(),
        );

    let ans_center = odd_anscombe(center_ycc[0], cns.a_y_dn, cns.b_y_dn);
    let sigma_ans = ((luma_strength * scale) / detail_preserve).max(MIN_SIGMA_DN);
    let sig_dg = ((cns.sigma_dg_dn * scale * luma_strength) / detail_preserve).max(MIN_SIGMA_DN);
    let sig_y_edge = ((cns.sigma_y_dn * scale * 2.0) / detail_preserve).max(MIN_SIGMA_DN);
    let sig_y_fresh = ((cns.sigma_y_dn * scale * luma_strength) / detail_preserve).max(MIN_SIGMA_DN);
    let sig_cr = (cns.sigma_cr_dn * scale * chroma_strength).max(MIN_SIGMA_DN);
    let sig_cb = (cns.sigma_cb_dn * scale * chroma_strength).max(MIN_SIGMA_DN);

    CellRangeScales {
        ans_center,
        inv_2_sig_ans2: 0.5 / (sigma_ans * sigma_ans),
        inv_2_sig_dg2: 0.5 / (sig_dg * sig_dg),
        inv_2_sig_yedge2: 0.5 / (sig_y_edge * sig_y_edge),
        inv_2_sig_y_fresh2: 0.5 / (sig_y_fresh * sig_y_fresh),
        inv_2_sig_cr2: 0.5 / (sig_cr * sig_cr),
        inv_2_sig_cb2: 0.5 / (sig_cb * sig_cb),
        a_y_dn: cns.a_y_dn,
        b_y_dn: cns.b_y_dn,
    }
}

/// Окно `(2*radius+1)×(2*radius+1)` ячеек с зажимом на границу кадра (полное совпадение с загрузкой тайла на GPU).
#[expect(
    clippy::too_many_arguments,
    reason = "локальная фильтрация одного окна ячеек по радиусу без промежуточного объекта"
)]
fn filter_cell_window(
    ycc_cells: &[[f32; 4]],
    cw: u32,
    ch: u32,
    cx: u32,
    cy: u32,
    center_ycc: [f32; 4],
    scales: &CellRangeScales,
    radius: i32,
) -> [f32; 4] {
    let mut sum_w_y = 0.0_f32;
    let mut sum_y = 0.0_f32;
    let mut sum_w_dg = 0.0_f32;
    let mut sum_dg = 0.0_f32;
    let mut sum_w_c = 0.0_f32;
    let mut sum_cr = 0.0_f32;
    let mut sum_cb = 0.0_f32;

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
            let ws_y = (-r2 * inv_2_luma_sp2).exp();
            let ws_c = (-r2 * inv_2_chroma_sp2).exp();

            // Разности в пространстве Анскомба (Y), Dg и цветности; центральная ячейка даёт вклад ≥ 1.0.
            let ans_n = odd_anscombe(nb[0], scales.a_y_dn, scales.b_y_dn);
            let dy_a = ans_n - scales.ans_center;
            let dy_a2 = dy_a * dy_a;
            let ddg = nb[3] - center_ycc[3];
            let dy_dn = nb[0] - center_ycc[0];
            let dcr = nb[1] - center_ycc[1];
            let dcb = nb[2] - center_ycc[2];

            let w_y = ws_y * (-dy_a2 * scales.inv_2_sig_ans2).exp();
            let w_dg = ws_y * (-ddg * ddg * scales.inv_2_sig_dg2 - dy_a2 * scales.inv_2_sig_ans2).exp();
            let w_c = ws_c
                * (-dy_dn * dy_dn * scales.inv_2_sig_yedge2
                    - dcr * dcr * scales.inv_2_sig_cr2
                    - dcb * dcb * scales.inv_2_sig_cb2)
                    .exp();

            sum_w_y += w_y;
            sum_y += w_y * nb[0];
            sum_w_dg += w_dg;
            sum_dg += w_dg * nb[3];
            sum_w_c += w_c;
            sum_cr += w_c * nb[1];
            sum_cb += w_c * nb[2];
        }
    }

    [sum_y / sum_w_y, sum_cr / sum_w_c, sum_cb / sum_w_c, sum_dg / sum_w_dg]
}

/// Записать очищенную ячейку обратно в плоскость, сохраняя обрезанные отсчёты бит-в-бит.
pub(super) fn write_cell_preserving_clipped(
    input: &FrameInput<'_>,
    geometry: &PlaneGeometry,
    cx: u32,
    cy: u32,
    orig_p: [f32; 4],
    clean_dn: [f32; 4],
    output: &mut [f32],
) {
    let x0 = cx * 2;
    let y0 = cy * 2;
    let offsets = [(0_u32, 0_u32), (1, 0), (0, 1), (1, 1)];
    for (k, (ox, oy)) in offsets.into_iter().enumerate() {
        let px = x0 + ox;
        let py = y0 + oy;
        let clip_level = input.clip.level(px, py).level();
        output[geometry.index(px, py)] = if orig_p[k] >= clip_level {
            orig_p[k]
        } else {
            clean_dn[k] * INV_DN_SCALE
        };
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::PixelSize;
    use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

    use super::*;
    use crate::anchored::ByteCount;
    use crate::clip::{ClipLevel, SensorSaturation};
    use crate::noise_thresholds::NoiseThresholds;
    use crate::plane::{ClipPlane, GainPlane, PlaneOrigin};
    use crate::spatial::params::{ChromaStrength, LumaStrength};
    use crate::spatial::{SpatialBypassReason, SpatialCountKind, SpatialOutcome, SpatialVariant, run_spatial_frame};

    fn test_noise() -> NoiseThresholds {
        let model = NoiseModel::from_channels([
            ChannelNoise {
                shot: 1.5e-3,
                read: 6.0e-5,
            },
            ChannelNoise {
                shot: 1.4e-3,
                read: 5.5e-5,
            },
            ChannelNoise {
                shot: 1.4e-3,
                read: 5.5e-5,
            },
            ChannelNoise {
                shot: 1.6e-3,
                read: 6.5e-5,
            },
        ])
        .unwrap();
        NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        })
    }

    fn make_scene(width: u32, height: u32, fill: impl Fn(u32, u32) -> f32) -> (MosaicPlane, GainPlane, ClipPlane) {
        let geom = PlaneGeometry::new(
            PixelSize::new(width, height),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let mut vals = Vec::with_capacity(geom.sample_count());
        for y in 0..height {
            for x in 0..width {
                vals.push(fill(x, y));
            }
        }
        let mosaic = MosaicPlane::new(geom, vals).unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        (mosaic, gains, clip)
    }

    #[test]
    fn smooth_noise_is_reduced_while_sharp_edge_and_clipped_pixels_are_preserved() {
        let (mosaic, gains, clip) = make_scene(24, 24, |x, y| {
            if x == 4 && y == 4 {
                return 1.05; // обрезанный отсчёт
            }
            let base = if x < 12 { 0.08 } else { 0.48 };
            let ripple = if ((x / 2 + y / 2) & 1) == 0 { 0.006 } else { -0.006 };
            base + ripple
        });
        let noise = test_noise();
        let params = SpatialParams::default();
        let (out, outcome) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::SingleFrame,
            &params,
        )
        .unwrap();
        assert_eq!(
            outcome,
            SpatialOutcome::Applied {
                count_source: SpatialCountKind::SingleFrame
            }
        );

        // Обрезанный отсчёт сохранён бит-в-бит.
        assert_eq!(out.value(4, 4).to_bits(), mosaic.value(4, 4).to_bits());

        // На гладком плато справа/слева шум сгладился ближе к среднему 0.08 / 0.48.
        let left_in_err = (mosaic.value(6, 12) - 0.08).abs();
        let left_out_err = (out.value(6, 12) - 0.08).abs();
        assert!(left_out_err < left_in_err * 0.5, "in={left_in_err}, out={left_out_err}");

        // Граница на x = 12 не размазывается: сторона 0.08 остаётся < 0.12, сторона 0.48 > 0.44.
        assert!(out.value(10, 12) < 0.12, "left edge={}", out.value(10, 12));
        assert!(out.value(12, 12) > 0.44, "right edge={}", out.value(12, 12));
    }

    #[test]
    fn negative_values_near_black_are_not_clamped_and_preserve_mean() {
        // Чередование ±0.004 вокруг 0: симметричная чистка сохраняет нулевое среднее и отрицательные значения.
        let (mosaic, gains, clip) = make_scene(16, 16, |x, y| {
            let s = if ((x / 2 + y / 2) & 1) == 0 { 0.004 } else { -0.004 };
            s - 0.001
        });
        let noise = test_noise();
        let (out, _) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        let mean: f32 = out.values().iter().sum::<f32>() / out.values().len() as f32;
        assert!((mean + 0.001).abs() < 5e-4, "mean={mean}");
        assert!(
            out.values().iter().any(|&v| v < 0.0),
            "ожидались отрицательные значения"
        );
    }

    #[test]
    fn channel_enables_affect_only_their_respective_components() {
        let (mosaic, gains, clip) = make_scene(16, 16, |x, y| {
            let luma_mod = if ((x / 2 + y / 2) & 1) == 0 { 0.015 } else { -0.015 };
            let cfa_chroma = match (x & 1, y & 1) {
                (0, 0) => 0.02,
                (1, 1) => -0.02,
                _ => 0.0,
            };
            let chroma_alt = if ((x / 2) & 1) == 0 { cfa_chroma } else { -cfa_chroma };
            0.20 + luma_mod + chroma_alt
        });
        let noise = test_noise();
        let geom = *mosaic.geometry();

        // Только цветность (`luma_strength = 0`): Y и Dg каждой ячейки неизменны.
        let chroma_only = SpatialParams {
            luma_strength: LumaStrength::new(0.0).unwrap(),
            chroma_strength: ChromaStrength::new(3.0).unwrap(),
            ..SpatialParams::default()
        };
        let (out_c, _) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::SingleFrame,
            &chroma_only,
        )
        .unwrap();
        for cy in 0..geom.height() / 2 {
            for cx in 0..geom.width() / 2 {
                let ycc_in = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&mosaic, cx, cy));
                let ycc_out = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&out_c, cx, cy));
                assert!((ycc_in[0] - ycc_out[0]).abs() < 1e-6, "Y изменилась");
                assert!((ycc_in[3] - ycc_out[3]).abs() < 1e-6, "Dg изменилась");
            }
        }

        // Только яркость (`chroma_strength = 0`): Cr и Cb каждой ячейки неизменны.
        let luma_only = SpatialParams {
            luma_strength: LumaStrength::new(2.0).unwrap(),
            chroma_strength: ChromaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let (out_y, _) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::SingleFrame,
            &luma_only,
        )
        .unwrap();
        for cy in 0..geom.height() / 2 {
            for cx in 0..geom.width() / 2 {
                let ycc_in = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&mosaic, cx, cy));
                let ycc_out = cell_to_ycc(BayerLayout::Rggb, read_cell_samples(&out_y, cx, cy));
                assert!((ycc_in[1] - ycc_out[1]).abs() < 1e-6, "Cr изменилась");
                assert!((ycc_in[2] - ycc_out[2]).abs() < 1e-6, "Cb изменилась");
            }
        }
    }

    #[test]
    fn accumulation_count_scales_denoising_and_errors_are_reported() {
        let (mosaic, gains, clip) = make_scene(16, 16, |x, y| {
            let ripple = if ((x / 2 + y / 2) & 1) == 0 { 0.008 } else { -0.008 };
            0.15 + ripple
        });
        let noise = test_noise();
        let params = SpatialParams::default();
        let cw = 8;
        let ch = 8;
        let counts_n1 = vec![ByteCount::encode(1.0, SensorSaturation::Unsaturated); cw * ch];
        let counts_n16 = vec![ByteCount::encode(16.0, SensorSaturation::Unsaturated); cw * ch];

        let (out_n1, _) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &counts_n1,
                cell_width: cw as u32,
                cell_height: ch as u32,
            },
            &params,
        )
        .unwrap();
        let (out_n16, _) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &counts_n16,
                cell_width: cw as u32,
                cell_height: ch as u32,
            },
            &params,
        )
        .unwrap();

        let err_n1 = (out_n1.value(8, 8) - 0.15).abs();
        let err_n16 = (out_n16.value(8, 8) - 0.15).abs();
        assert!(err_n1 < err_n16, "при N=1 чистка должна быть сильнее, чем при N=16");

        // Ошибки границ: несовпадение карты накопления и пропуск без карты.
        let bad_counts = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &[1; 4],
                cell_width: 2,
                cell_height: 2,
            },
            &params,
        );
        assert!(matches!(bad_counts, Err(SpatialError::CountMapMismatch { .. })));

        let (bypass_out, bypass_outcome) = run_spatial_frame(
            SpatialVariant::Bilateral,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::Missing,
            &params,
        )
        .unwrap();
        assert_eq!(
            bypass_outcome,
            SpatialOutcome::Bypassed(SpatialBypassReason::NoCountMap)
        );
        assert_eq!(bypass_out.values(), mosaic.values());
    }

    #[test]
    fn bilateral_3x3_reduces_noise_preserves_clipped_and_ignores_distance2_impulse() {
        let geom = PlaneGeometry::new(
            PixelSize::new(24, 24),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(0.9).unwrap());
        let noise = test_noise();
        let model = match &noise {
            NoiseThresholds::Ready(m) => m,
            NoiseThresholds::Unavailable(_) => unreachable!(),
        };
        let mut samples = vec![0.15_f32; geom.sample_count()];
        // Небольшой шум в центре (8, 8) и обрезанный отсчёт в (2, 2), а также импульс на расстоянии 2 ячейки.
        samples[geom.index(8, 8)] = 0.16;
        samples[geom.index(9, 8)] = 0.14;
        samples[geom.index(2, 2)] = 0.95;
        // Ячейка (6, 4) отстоит на dx = +2 ячейки от (4, 4) -> вне окна 3×3, но внутри 5×5.
        samples[geom.index(12, 8)] = 0.175;
        samples[geom.index(13, 8)] = 0.175;
        samples[geom.index(12, 9)] = 0.175;
        samples[geom.index(13, 9)] = 0.175;

        let mosaic = MosaicPlane::new(geom, samples).unwrap();
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clip,
        };
        let params = SpatialParams::default();
        let out_3x3 = run_bilateral_3x3(&input, model, SpatialCountInput::SingleFrame, &params).unwrap();
        let out_5x5 = run_bilateral(&input, model, SpatialCountInput::SingleFrame, &params).unwrap();

        assert!((out_3x3.value(8, 8) - 0.15).abs() < (mosaic.value(8, 8) - 0.15).abs());
        assert_eq!(out_3x3.value(2, 2).to_bits(), 0.95_f32.to_bits());
        assert!(
            (out_3x3.value(8, 8) - out_5x5.value(8, 8)).abs() > 1e-4,
            "импульс на расстоянии 2 ячейки должен влиять на 5×5, но не на 3×3"
        );
    }
}
