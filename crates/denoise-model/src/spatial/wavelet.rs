//! Кандидат 1 пространственного слоя: 3-уровневый стационарный вейвлет (`à trous`) в пространстве
//! ячеек 2×2 `(Y, Cr, Cb, Dg)` в единицах DN (`1024.0`).
//!
//! # Архитектура этапа
//! 1. Упаковка (`pack_cell_ycc_and_sigma`): перевод каждой ячейки 2×2 в `(Y, Cr, Cb, Dg)` DN и расчёт
//!    эффективных порогов `1σ` по модели шума (`cell_ycc_noise_dn`), эффективному числу кадров `n_eff`
//!    (`count_noise_scale`) и теневому усилению (`shadow_multiplier` от `|Y|`, что сохраняет чётную
//!    симметрию и исключает сдвиг чёрного).
//! 2. Три уровня стационарного `à trous` с шагами `1, 2, 4` (`atrous_level_step`): отделимый
//!    биномиальный фильтр `[1, 2, 1]/4 × [1, 2, 1]/4` с зажатыми краями, нечётное неотрицательное
//!    сжатие Гаррота по каналам `Y` и `Dg` и связанное векторное сжатие Гаррота по цветности `(Cr, Cb)`.
//! 3. Сборка (`reconstruct_wavelet_cells`): суммирование `low2 + detail_acc`, точное сохранение
//!    нетронутых каналов при нулевой силе (`luma_strength == 0` или `chroma_strength == 0`), обратное
//!    преобразование `ycc_to_cell` и побитовое сохранение обрезанных отсчётов (`>= clip_level`).

use crate::driver::FrameInput;
use crate::memory::{FramePart, GeometryMismatch};
use crate::noise_thresholds::SampleNoise;
use crate::plane::{BayerLayout, MosaicPlane, PlaneGeometry};

use super::SpatialError;
use super::cell_effective_count;
use super::cell_transform::{SPATIAL_DN_SCALE, cell_to_ycc, cell_ycc_noise_dn, plane_cell_layout, ycc_to_cell};
use super::count_input::SpatialCountInput;
use super::params::{SpatialParams, count_noise_scale, shadow_multiplier};

/// Масштабы порога по 3 уровням вейвлета для яркостных каналов (`Y`, `Dg`).
const LEVEL_Y_SCALES: [f32; 3] = [0.80, 0.45, 0.25];
/// Масштабы порога по 3 уровням вейвлета для цветовых каналов (`Cr`, `Cb`).
const LEVEL_C_SCALES: [f32; 3] = [0.85, 0.65, 0.50];
/// Шаги дырявой решётки `à trous` на уровнях `0, 1, 2`.
const ATROUS_STEPS: [i32; 3] = [1, 2, 4];

/// Выполнить 3-уровневую пространственную вейвлет-очистку одного кадра мозаики на CPU.
pub fn run_wavelet(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<MosaicPlane, SpatialError> {
    let geometry = validate_wavelet_inputs(input, counts)?;
    if params.is_zero_strength() {
        return Ok(input.mosaic.clone());
    }

    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    let cell_count = (cw as usize) * (ch as usize);
    let cell_layout = plane_cell_layout(&geometry);

    let (mut ycc_cur, sigma_eff) =
        pack_cell_ycc_and_sigma(input, noise, counts, params, &geometry, cell_layout, cw, ch);
    let mut ycc_next = vec![[0.0_f32; 4]; cell_count];
    let mut detail_acc = vec![[0.0_f32; 4]; cell_count];

    for (level, &step_size) in ATROUS_STEPS.iter().enumerate() {
        atrous_level_step(
            &ycc_cur,
            &sigma_eff,
            &mut ycc_next,
            &mut detail_acc,
            cw,
            ch,
            step_size,
            LEVEL_Y_SCALES[level],
            LEVEL_C_SCALES[level],
            params,
        );
        std::mem::swap(&mut ycc_cur, &mut ycc_next);
    }

    Ok(reconstruct_wavelet_cells(
        input,
        &geometry,
        cell_layout,
        &ycc_cur,
        &detail_acc,
        cw,
        ch,
        params,
    ))
}

/// Проверить геометрию плоскостей, чётность сторон (кратно ячейке 2×2) и размер карты накопления.
fn validate_wavelet_inputs(
    input: &FrameInput<'_>,
    counts: SpatialCountInput<'_>,
) -> Result<PlaneGeometry, SpatialError> {
    let geometry = *input.mosaic.geometry();
    if input.gains.geometry() != &geometry {
        return Err(SpatialError::Geometry(GeometryMismatch { part: FramePart::Gains }));
    }
    if input.clip.geometry() != &geometry {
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
    Ok(geometry)
}

/// Упаковать все ячейки 2×2 в `(Y, Cr, Cb, Dg)` DN и посчитать эффективные пороги `1σ` в DN.
#[expect(
    clippy::too_many_arguments,
    reason = "внутренний этап пайплайна принимает проверенные срезы и размерности сетки без лишних обёрток"
)]
fn pack_cell_ycc_and_sigma(
    input: &FrameInput<'_>,
    noise: &SampleNoise,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
    geometry: &PlaneGeometry,
    cell_layout: BayerLayout,
    cw: u32,
    ch: u32,
) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
    let cell_count = (cw as usize) * (ch as usize);
    let mut ycc_cells = Vec::with_capacity(cell_count);
    let mut sigma_cells = Vec::with_capacity(cell_count);

    let all_coeffs = noise.shader_coefficients();
    let inv_dn = 1.0 / SPATIAL_DN_SCALE;
    let luma_strength = params.luma_strength.value();
    let chroma_strength = params.chroma_strength.value();
    let shadow_boost = params.shadow_boost.multiplier();
    let shadow_level = params.shadow_level.fraction_of_white();
    let fresh_boost = params.fresh_boost.value();

    for cy in 0..ch {
        let y0 = cy * 2;
        let y1 = y0 + 1;
        for cx in 0..cw {
            let x0 = cx * 2;
            let x1 = x0 + 1;

            let p_dn = [
                input.mosaic.value(x0, y0) * SPATIAL_DN_SCALE,
                input.mosaic.value(x1, y0) * SPATIAL_DN_SCALE,
                input.mosaic.value(x0, y1) * SPATIAL_DN_SCALE,
                input.mosaic.value(x1, y1) * SPATIAL_DN_SCALE,
            ];
            let ycc = cell_to_ycc(cell_layout, p_dn);

            let gains = [
                input.gains.gain(x0, y0).value() as f32,
                input.gains.gain(x1, y0).value() as f32,
                input.gains.gain(x0, y1).value() as f32,
                input.gains.gain(x1, y1).value() as f32,
            ];
            let cell_coeffs = [
                all_coeffs[geometry.quad_position(x0, y0).index()],
                all_coeffs[geometry.quad_position(x1, y0).index()],
                all_coeffs[geometry.quad_position(x0, y1).index()],
                all_coeffs[geometry.quad_position(x1, y1).index()],
            ];
            let cns = cell_ycc_noise_dn(cell_layout, p_dn, gains, cell_coeffs);

            let n_eff = cell_effective_count(counts, cx, cy, cw);
            // Модуль `|Y|` сохраняет чётную симметрию порога около 0 → нулевой сдвиг чёрного.
            let linear_y = (ycc[0] * inv_dn).abs();
            let shadow_mult = shadow_multiplier(linear_y, shadow_boost, shadow_level);
            let scale = count_noise_scale(n_eff, fresh_boost) * shadow_mult;

            let sigma = [
                cns.sigma_y_dn * scale * luma_strength,
                cns.sigma_cr_dn * scale * chroma_strength,
                cns.sigma_cb_dn * scale * chroma_strength,
                cns.sigma_dg_dn * scale * luma_strength,
            ];

            ycc_cells.push(ycc);
            sigma_cells.push(sigma);
        }
    }

    (ycc_cells, sigma_cells)
}

/// Один проход `à trous` (уровень 0, 1 или 2): сглаживание 3×3 B3-сплайном с шагом `step_size`,
/// выделение и сжатие деталей, накопление очищенных деталей в `detail_acc`.
#[expect(
    clippy::too_many_arguments,
    reason = "прямое отображение параметров одного уровня à trous на входные/выходные буферы"
)]
fn atrous_level_step(
    ycc_in: &[[f32; 4]],
    sigma_eff: &[[f32; 4]],
    ycc_out: &mut [[f32; 4]],
    detail_acc: &mut [[f32; 4]],
    cw: u32,
    ch: u32,
    step_size: i32,
    level_y: f32,
    level_c: f32,
    params: &SpatialParams,
) {
    let max_x = cw as i32 - 1;
    let max_y = ch as i32 - 1;
    let luma_strength = params.luma_strength.value();
    let chroma_strength = params.chroma_strength.value();
    let detail_preserve = params.detail_preserve.value();
    let p_inv2 = 1.0 / (detail_preserve * detail_preserve);

    for cy in 0..ch as i32 {
        let ym = (cy - step_size).max(0) as usize;
        let y0 = cy as usize;
        let yp = (cy + step_size).min(max_y) as usize;

        let row_m = ym * cw as usize;
        let row_0 = y0 * cw as usize;
        let row_p = yp * cw as usize;

        for cx in 0..cw as i32 {
            let xm = (cx - step_size).max(0) as usize;
            let x0 = cx as usize;
            let xp = (cx + step_size).min(max_x) as usize;

            let idx = row_0 + x0;
            let cur = ycc_in[idx];

            // Отделимое ядро [1, 2, 1]/4 × [1, 2, 1]/4 по 9 узлам сетки.
            let c_mm = ycc_in[row_m + xm];
            let c_0m = ycc_in[row_m + x0];
            let c_pm = ycc_in[row_m + xp];
            let c_m0 = ycc_in[row_0 + xm];
            let c_p0 = ycc_in[row_0 + xp];
            let c_mp = ycc_in[row_p + xm];
            let c_0p = ycc_in[row_p + x0];
            let c_pp = ycc_in[row_p + xp];

            let mut low = [0.0_f32; 4];
            let mut d = [0.0_f32; 4];
            for k in 0..4 {
                let r_m = c_mm[k] + 2.0 * c_0m[k] + c_pm[k];
                let r_0 = c_m0[k] + 2.0 * cur[k] + c_p0[k];
                let r_p = c_mp[k] + 2.0 * c_0p[k] + c_pp[k];
                low[k] = (r_m + 2.0 * r_0 + r_p) * (1.0 / 16.0);
                d[k] = cur[k] - low[k];
            }

            let d_clean = shrink_detail(
                d,
                sigma_eff[idx],
                level_y,
                level_c,
                p_inv2,
                luma_strength,
                chroma_strength,
            );
            ycc_out[idx] = low;
            for k in 0..4 {
                detail_acc[idx][k] += d_clean[k];
            }
        }
    }
}

/// Нечётное неотрицательное сжатие Гаррота для `(Y, Dg)` и связанное для пары `(Cr, Cb)`.
/// Нечётная симметрия `shrink(-d) == -shrink(d)` гарантирует отсутствие сдвига чёрного.
#[inline]
fn shrink_detail(
    d: [f32; 4],
    sig: [f32; 4],
    level_y: f32,
    level_c: f32,
    p_inv2: f32,
    luma_strength: f32,
    chroma_strength: f32,
) -> [f32; 4] {
    let (d_y_clean, d_dg_clean) = if luma_strength == 0.0 {
        (d[0], d[3])
    } else {
        let t_y = sig[0] * level_y;
        let t_dg = sig[3] * level_y;
        let dy2 = d[0] * d[0];
        let keep_y = dy2 / (dy2 + t_y * t_y * p_inv2 + 1e-12);
        let ddg2 = d[3] * d[3];
        let keep_dg = ddg2 / (ddg2 + t_dg * t_dg * p_inv2 + 1e-12);
        (d[0] * keep_y, d[3] * keep_dg)
    };

    let (d_cr_clean, d_cb_clean) = if chroma_strength == 0.0 {
        (d[1], d[2])
    } else {
        let t_cr = (sig[1] * level_c).max(1e-6);
        let t_cb = (sig[2] * level_c).max(1e-6);
        let nr = d[1] / t_cr;
        let nb = d[2] / t_cb;
        let r2 = nr * nr + nb * nb;
        let keep_c = r2 / (r2 + p_inv2 + 1e-12);
        (d[1] * keep_c, d[2] * keep_c)
    };

    [d_y_clean, d_cr_clean, d_cb_clean, d_dg_clean]
}

/// Собрать очищенную мозаику из `low2 + detail_acc` и сохранить обрезанные отсчёты бит-в-бит.
#[expect(
    clippy::too_many_arguments,
    reason = "сборка итоговой плоскости из промежуточных буферов ячейки"
)]
fn reconstruct_wavelet_cells(
    input: &FrameInput<'_>,
    geometry: &PlaneGeometry,
    cell_layout: BayerLayout,
    ycc_low2: &[[f32; 4]],
    detail_acc: &[[f32; 4]],
    cw: u32,
    ch: u32,
    params: &SpatialParams,
) -> MosaicPlane {
    let mut out = vec![0.0_f32; geometry.sample_count()];
    let inv_dn = 1.0 / SPATIAL_DN_SCALE;
    let luma_zero = params.luma_strength.value() == 0.0;
    let chroma_zero = params.chroma_strength.value() == 0.0;

    for cy in 0..ch {
        let y0 = cy * 2;
        let y1 = y0 + 1;
        for cx in 0..cw {
            let x0 = cx * 2;
            let x1 = x0 + 1;
            let idx = cy as usize * cw as usize + cx as usize;

            let mut clean_ycc = [
                ycc_low2[idx][0] + detail_acc[idx][0],
                ycc_low2[idx][1] + detail_acc[idx][1],
                ycc_low2[idx][2] + detail_acc[idx][2],
                ycc_low2[idx][3] + detail_acc[idx][3],
            ];

            let orig_p = [
                input.mosaic.value(x0, y0),
                input.mosaic.value(x1, y0),
                input.mosaic.value(x0, y1),
                input.mosaic.value(x1, y1),
            ];

            // При нулевой силе одного из каналов восстанавливаем его точно по исходной ячейке.
            if luma_zero || chroma_zero {
                let orig_ycc = cell_to_ycc(
                    cell_layout,
                    [
                        orig_p[0] * SPATIAL_DN_SCALE,
                        orig_p[1] * SPATIAL_DN_SCALE,
                        orig_p[2] * SPATIAL_DN_SCALE,
                        orig_p[3] * SPATIAL_DN_SCALE,
                    ],
                );
                if luma_zero {
                    clean_ycc[0] = orig_ycc[0];
                    clean_ycc[3] = orig_ycc[3];
                }
                if chroma_zero {
                    clean_ycc[1] = orig_ycc[1];
                    clean_ycc[2] = orig_ycc[2];
                }
            }

            let clean_dn = ycc_to_cell(cell_layout, clean_ycc);
            let mut clean_p = [
                clean_dn[0] * inv_dn,
                clean_dn[1] * inv_dn,
                clean_dn[2] * inv_dn,
                clean_dn[3] * inv_dn,
            ];

            let coords = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];
            for (k, (px, py)) in coords.into_iter().enumerate() {
                if orig_p[k] >= input.clip.level(px, py).level() {
                    clean_p[k] = orig_p[k];
                }
                out[geometry.index(px, py)] = clean_p[k];
            }
        }
    }

    MosaicPlane::from_checked(*geometry, out)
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
    use crate::spatial::{SpatialOutcome, SpatialVariant, run_spatial_frame};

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

    fn run_test_frame(
        mosaic: &MosaicPlane,
        gains: &GainPlane,
        clip: &ClipPlane,
        noise: &NoiseThresholds,
        counts: SpatialCountInput<'_>,
        params: &SpatialParams,
    ) -> MosaicPlane {
        let (out, _) = run_spatial_frame(
            SpatialVariant::Wavelet,
            &FrameInput { mosaic, gains, clip },
            noise,
            counts,
            params,
        )
        .unwrap();
        out
    }

    fn make_frame(
        width: u32,
        height: u32,
        layout: BayerLayout,
        values: Vec<f32>,
    ) -> (MosaicPlane, GainPlane, ClipPlane) {
        let geom = PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
        let mosaic = MosaicPlane::new(geom, values).unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        (mosaic, gains, clip)
    }

    fn cell_ycc_at(plane: &MosaicPlane, layout: BayerLayout, cx: u32, cy: u32) -> [f32; 4] {
        let (x0, y0) = (cx * 2, cy * 2);
        cell_to_ycc(
            layout,
            [
                plane.value(x0, y0),
                plane.value(x0 + 1, y0),
                plane.value(x0, y0 + 1),
                plane.value(x0 + 1, y0 + 1),
            ],
        )
    }

    #[test]
    fn wavelet_rejects_odd_extent_and_mismatched_counts() {
        let geom =
            PlaneGeometry::new(PixelSize::new(5, 4), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb).unwrap();
        let mosaic = MosaicPlane::new(geom, vec![0.1; 20]).unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let NoiseThresholds::Ready(sample_noise) = test_noise() else {
            panic!("модель готова");
        };
        let err = run_wavelet(
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &sample_noise,
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap_err();
        assert!(matches!(err, SpatialError::OddPlaneExtent { width: 5, height: 4 }));

        let (mosaic_even, gains_even, clip_even) = make_frame(8, 8, BayerLayout::Rggb, vec![0.1; 64]);
        let bad_counts = SpatialCountInput::CellByteCounts {
            counts: &[1; 9],
            cell_width: 3,
            cell_height: 3,
        };
        let count_err = run_wavelet(
            &FrameInput {
                mosaic: &mosaic_even,
                gains: &gains_even,
                clip: &clip_even,
            },
            &sample_noise,
            bad_counts,
            &SpatialParams::default(),
        )
        .unwrap_err();
        assert!(matches!(count_err, SpatialError::CountMapMismatch { .. }));
    }

    #[test]
    fn wavelet_is_odd_symmetric_around_zero_and_preserves_clipped_pixels() {
        let width = 16;
        let height = 16;
        let mut pos_vals = vec![0.0_f32; (width * height) as usize];
        for y in 0..height {
            for x in 0..width {
                // Строго нулевое среднее, симметричное чередование с отрицательными значениями у чёрного.
                let sign = if ((x + y) & 1) == 0 { 1.0 } else { -1.0 };
                pos_vals[(y * width + x) as usize] = sign * 0.015;
            }
        }
        let neg_vals: Vec<f32> = pos_vals.iter().map(|v| -v).collect();
        let (m_pos, g_pos, c_pos) = make_frame(width, height, BayerLayout::Bggr, pos_vals);
        let (m_neg, g_neg, c_neg) = make_frame(width, height, BayerLayout::Bggr, neg_vals);
        let th = test_noise();
        let params = SpatialParams::default();

        let (out_pos, outcome) = run_spatial_frame(
            SpatialVariant::Wavelet,
            &FrameInput {
                mosaic: &m_pos,
                gains: &g_pos,
                clip: &c_pos,
            },
            &th,
            SpatialCountInput::SingleFrame,
            &params,
        )
        .unwrap();
        assert!(matches!(outcome, SpatialOutcome::Applied { .. }));
        let out_neg = run_test_frame(&m_neg, &g_neg, &c_neg, &th, SpatialCountInput::SingleFrame, &params);

        // Отражение знака входа точно отражает выход — смещение чёрного строго 0.
        for (&p, &n) in out_pos.values().iter().zip(out_neg.values()) {
            assert!((p + n).abs() < 1e-6, "нарушена нечётная симметрия: {p} vs {n}");
        }
        assert!(
            out_pos.values().iter().any(|&v| v < 0.0),
            "отрицательные отсчёты не зажаты"
        );

        // Обрезанные отсчёты сохраняются побитово.
        let mut clipped_vals = vec![0.12_f32; (width * height) as usize];
        clipped_vals[5 * width as usize + 6] = 1.0;
        clipped_vals[5 * width as usize + 7] = 1.25;
        let (m_clip, g_clip, c_clip) = make_frame(width, height, BayerLayout::Rggb, clipped_vals.clone());
        let out_clip = run_test_frame(&m_clip, &g_clip, &c_clip, &th, SpatialCountInput::SingleFrame, &params);
        assert_eq!(
            out_clip.value(6, 5).to_bits(),
            clipped_vals[5 * width as usize + 6].to_bits()
        );
        assert_eq!(
            out_clip.value(7, 5).to_bits(),
            clipped_vals[5 * width as usize + 7].to_bits()
        );
    }

    #[test]
    fn zero_luma_or_zero_chroma_preserves_corresponding_ycc_components_and_count_map_scales_denoising() {
        let width = 16;
        let height = 16;
        let mut vals = vec![0.0_f32; (width * height) as usize];
        for y in 0..height {
            for x in 0..width {
                let checker = if ((x / 2 + y / 2) & 1) == 0 { 0.02 } else { -0.02 };
                let chroma = if (x & 1) == 0 && (y & 1) == 0 { 0.015 } else { 0.0 };
                vals[(y * width + x) as usize] = 0.15 + checker + chroma;
            }
        }
        let (mosaic, gains, clip) = make_frame(width, height, BayerLayout::Grbg, vals);
        let th = test_noise();

        let luma_zero_params = SpatialParams {
            luma_strength: LumaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let out_luma_zero = run_test_frame(
            &mosaic,
            &gains,
            &clip,
            &th,
            SpatialCountInput::SingleFrame,
            &luma_zero_params,
        );
        let layout = plane_cell_layout(mosaic.geometry());
        for cy in 0..height / 2 {
            for cx in 0..width / 2 {
                let orig = cell_ycc_at(&mosaic, layout, cx, cy);
                let out = cell_ycc_at(&out_luma_zero, layout, cx, cy);
                assert!((orig[0] - out[0]).abs() < 1e-6, "Y изменилась при luma_strength=0");
                assert!((orig[3] - out[3]).abs() < 1e-6, "Dg изменилась при luma_strength=0");
            }
        }

        let chroma_zero_params = SpatialParams {
            chroma_strength: ChromaStrength::new(0.0).unwrap(),
            ..SpatialParams::default()
        };
        let out_chroma_zero = run_test_frame(
            &mosaic,
            &gains,
            &clip,
            &th,
            SpatialCountInput::SingleFrame,
            &chroma_zero_params,
        );
        for cy in 0..height / 2 {
            for cx in 0..width / 2 {
                let orig = cell_ycc_at(&mosaic, layout, cx, cy);
                let out = cell_ycc_at(&out_chroma_zero, layout, cx, cy);
                assert!((orig[1] - out[1]).abs() < 1e-6, "Cr изменилась при chroma_strength=0");
                assert!((orig[2] - out[2]).abs() < 1e-6, "Cb изменилась при chroma_strength=0");
            }
        }

        // При N = 16 порог существенно ниже, чем при N = 1: детали сохраняются сильнее (ближе ко входу).
        let cell_count = ((width / 2) * (height / 2)) as usize;
        let high_count_bytes = vec![ByteCount::encode(16.0, SensorSaturation::Unsaturated); cell_count];
        let out_n1 = run_test_frame(
            &mosaic,
            &gains,
            &clip,
            &th,
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        );
        let out_n16 = run_test_frame(
            &mosaic,
            &gains,
            &clip,
            &th,
            SpatialCountInput::CellByteCounts {
                counts: &high_count_bytes,
                cell_width: width / 2,
                cell_height: height / 2,
            },
            &SpatialParams::default(),
        );
        let diff_n1: f32 = out_n1
            .values()
            .iter()
            .zip(mosaic.values())
            .map(|(a, b)| (a - b).abs())
            .sum();
        let diff_n16: f32 = out_n16
            .values()
            .iter()
            .zip(mosaic.values())
            .map(|(a, b)| (a - b).abs())
            .sum();
        assert!(
            diff_n1 > diff_n16,
            "при N=1 чистка должна быть сильнее, чем при N=16: diff_n1={diff_n1} vs diff_n16={diff_n16}"
        );
    }
}
