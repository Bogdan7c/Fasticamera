//! Эталонный ресэмплер сетки превью (area-box по фазам CFA 2×2), честный расчёт `K_eff` и перевод движения.
//!
//! # Зачем
//! При уменьшении кадра превью (например, с `2048×1536` ячеек сенсора до `1440×1080` ячеек экрана `1080×1440`)
//! каждая выходная ячейка собирается линейным усреднением ячеек исходного кадрирования строго по своей
//! позиции CFA (`R`, `G1`, `G2`, `B` никогда не смешиваются).
//!
//! Эффективное число усреднённых отсчётов `K_eff = 1 / ∑ w_i²` для дробного шага (`1.422×`) заметно
//! отличается от наивного произведения шагов `s_x · s_y`: например, `2048×1536 → 1440×1080` даёт
//! `s_x · s_y ≈ 2.02`, а честное `K_eff ≈ 3.45` (каждая нить усредняет 2–3 отсчёта по оси, а не `√2`).
//! Именно `K_eff` сохраняет правильные пороги `HotPixels`, `Anchored CR5` и `Bilateral 5×5`.

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_motion::{PixelDistance, TargetToReference};
use noise_model::{InvalidAveragingFactor, QuadPosition, SampleAveragingFactor};

use crate::alignment::{PlanePoint, PlaneTransform};
use crate::params::{AlignmentTolerance, InvalidAlignmentTolerance};
use crate::plane::{MosaicPlane, PlaneError, PlaneGeometry, PlaneOrigin};

/// Итоговый коэффициент усреднения `K_eff` вдоль одной оси для равномерного 1D area-box
/// фильтра `src_cells → dst_cells` (в ячейках 2×2).
///
/// Для каждой выходной ячейки `u ∈ 0..dst_cells` окно `[u·s, (u+1)·s]` (`s = src_cells / dst_cells`)
/// накрывает исходные ячейки `ix` с весами перекрытия `w_ix`. Считается среднее по всем `u` значение
/// `∑ (w_ix / ∑ w)²`, и возвращается его обратная величина.
pub fn effective_averaging_factor_1d(
    src_cells: u32,
    dst_cells: u32,
) -> Result<SampleAveragingFactor, InvalidAveragingFactor> {
    if src_cells == 0 || dst_cells == 0 {
        return Err(InvalidAveragingFactor::OutOfRange { value: 0.0 });
    }
    if src_cells <= dst_cells {
        return Ok(SampleAveragingFactor::UNITY);
    }
    let scale = f64::from(src_cells) / f64::from(dst_cells);
    let mut sum_inv_k = 0.0_f64;
    let mut weights = Vec::new();
    for u in 0..dst_cells {
        let x0 = f64::from(u) * scale;
        let x1 = f64::from(u + 1) * scale;
        let ix_start = (x0.floor() as u32).min(src_cells - 1);
        let ix_end = ((x1.ceil() as u32).max(ix_start + 1)).min(src_cells);
        weights.clear();
        for ix in ix_start..ix_end {
            let left = f64::from(ix).max(x0);
            let right = f64::from(ix + 1).min(x1);
            let w = right - left;
            if w > 0.0 {
                weights.push(w);
            }
        }
        let k_u = SampleAveragingFactor::from_normalized_weights(&weights)?;
        sum_inv_k += 1.0 / k_u.value();
    }
    let mean_inv_k = sum_inv_k / f64::from(dst_cells);
    SampleAveragingFactor::new((1.0 / mean_inv_k).max(1.0))
}

/// Двумерный коэффициент усреднения `K_eff = K_x · K_y` для разделимого area-box фильтра по ячейкам CFA.
pub fn effective_averaging_factor_2d(
    src_cells: (u32, u32),
    dst_cells: (u32, u32),
) -> Result<SampleAveragingFactor, InvalidAveragingFactor> {
    let kx = effective_averaging_factor_1d(src_cells.0, dst_cells.0)?;
    let ky = effective_averaging_factor_1d(src_cells.1, dst_cells.1)?;
    kx.combine(ky)
}

/// Линейно ресэмплирует мозаику `src` из области `src_crop` (в координатах плоскости `src`, кратно 2)
/// на сетку `dst_cells_w × dst_cells_h` ячеек CFA 2×2 с разделением по фазам, повторяя формулу GPU.
pub fn resample_mosaic_area_box(
    src: &MosaicPlane,
    src_crop: PixelRect,
    dst_cells: (u32, u32),
    dst_origin: PlaneOrigin,
) -> Result<MosaicPlane, PlaneError> {
    let src_geom = src.geometry();
    let src_crop_cells_w = src_crop.size.width / 2;
    let src_crop_cells_h = src_crop.size.height / 2;
    let src_crop_off_cx = src_crop.left / 2;
    let src_crop_off_cy = src_crop.top / 2;
    let (dst_cw, dst_ch) = dst_cells;
    let dst_geom = PlaneGeometry::new(
        PixelSize::new(dst_cw.saturating_mul(2), dst_ch.saturating_mul(2)),
        dst_origin,
        src_geom.layout(),
    )
    .map_err(|_| PlaneError::LengthMismatch {
        expected: (dst_cw as usize) * (dst_ch as usize) * 4,
        actual: 0,
    })?;

    let scale_x = f64::from(src_crop_cells_w) / f64::from(dst_cw.max(1));
    let scale_y = f64::from(src_crop_cells_h) / f64::from(dst_ch.max(1));
    let mut dst_values = vec![0.0_f32; dst_geom.sample_count()];

    for v in 0..dst_ch {
        let y0 = f64::from(v) * scale_y;
        let y1 = f64::from(v + 1) * scale_y;
        let iy_start = (y0.floor() as u32).min(src_crop_cells_h - 1);
        let iy_end = ((y1.ceil() as u32).max(iy_start + 1)).min(src_crop_cells_h);

        for u in 0..dst_cw {
            let x0 = f64::from(u) * scale_x;
            let x1 = f64::from(u + 1) * scale_x;
            let ix_start = (x0.floor() as u32).min(src_crop_cells_w - 1);
            let ix_end = ((x1.ceil() as u32).max(ix_start + 1)).min(src_crop_cells_w);

            let mut sums = [0.0_f64; QuadPosition::COUNT];
            let mut sum_w = 0.0_f64;

            for iy in iy_start..iy_end {
                let wy = f64::from(iy + 1).min(y1) - f64::from(iy).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                let sy_base = (src_crop_off_cy + iy) * 2;
                for ix in ix_start..ix_end {
                    let wx = f64::from(ix + 1).min(x1) - f64::from(ix).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let sx_base = (src_crop_off_cx + ix) * 2;
                    sums[0] += w * f64::from(src.value(sx_base, sy_base));
                    sums[1] += w * f64::from(src.value(sx_base + 1, sy_base));
                    sums[2] += w * f64::from(src.value(sx_base, sy_base + 1));
                    sums[3] += w * f64::from(src.value(sx_base + 1, sy_base + 1));
                    sum_w += w;
                }
            }

            let inv_w = if sum_w > 0.0 { 1.0 / sum_w } else { 0.0 };
            let dx = u * 2;
            let dy = v * 2;
            dst_values[dst_geom.index(dx, dy)] = (sums[0] * inv_w) as f32;
            dst_values[dst_geom.index(dx + 1, dy)] = (sums[1] * inv_w) as f32;
            dst_values[dst_geom.index(dx, dy + 1)] = (sums[2] * inv_w) as f32;
            dst_values[dst_geom.index(dx + 1, dy + 1)] = (sums[3] * inv_w) as f32;
        }
    }

    MosaicPlane::new(dst_geom, dst_values)
}

/// Переводит гомографию `TargetToReference` из пикселей буфера сенсора в координаты мозаики сетки превью.
///
/// Точка `q = (q_x, q_y)` виртуальной мозаики превью соответствует точке буфера сенсора
/// `(crop_origin.left + q_x · scale_x, crop_origin.top + q_y · scale_y)`.
pub fn scale_motion_to_preview(
    transform: &TargetToReference,
    crop_origin: PlaneOrigin,
    scale_x: f64,
    scale_y: f64,
) -> PlaneTransform {
    let sx = scale_x.max(1e-9);
    let sy = scale_y.max(1e-9);
    let left = f64::from(crop_origin.left);
    let top = f64::from(crop_origin.top);
    // P -> Sensor: [sx, 0, left; 0, sy, top; 0, 0, 1]
    let p_to_sensor = [[sx, 0.0, left], [0.0, sy, top], [0.0, 0.0, 1.0]];
    // Sensor -> P: [1/sx, 0, -left/sx; 0, 1/sy, -top/sy; 0, 0, 1]
    let sensor_to_p = [[1.0 / sx, 0.0, -left / sx], [0.0, 1.0 / sy, -top / sy], [0.0, 0.0, 1.0]];
    let m = mat_mul(&sensor_to_p, &mat_mul(&transform.matrix, &p_to_sensor));
    PlaneTransform::from_matrix(m)
}

/// Переводит ожидаемую ошибку совмещения из пикселей сенсора в пиксели сетки превью.
pub fn scale_expected_error_to_preview(sensor_error: PixelDistance, scale_x: f64, scale_y: f64) -> PixelDistance {
    let min_scale = scale_x.min(scale_y).max(1e-9);
    PixelDistance(sensor_error.pixels() / min_scale)
}

/// Переводит допуск совмещения в пикселях сенсора (`0.6 px`, DN70) в единицы сетки превью.
pub fn scale_alignment_tolerance_to_preview(
    sensor_tolerance: AlignmentTolerance,
    scale_x: f64,
    scale_y: f64,
) -> Result<AlignmentTolerance, InvalidAlignmentTolerance> {
    let min_scale = scale_x.min(scale_y).max(1e-9);
    AlignmentTolerance::new(sensor_tolerance.pixels() / min_scale)
}

/// Маппит точку мозаики сетки превью в непрерывную точку исходного сенсорного буфера (полезно для сверки).
pub fn preview_point_to_sensor(point: PlanePoint, crop_origin: PlaneOrigin, scale_x: f64, scale_y: f64) -> PlanePoint {
    PlanePoint {
        x: f64::from(crop_origin.left) + point.x * scale_x,
        y: f64::from(crop_origin.top) + point.y * scale_y,
    }
}

fn mat_mul(left: &[[f64; 3]; 3], right: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0_f64; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = (0..3).map(|k| left[r][k] * right[k][c]).sum();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anchored::{AlignmentReference, AnchorFrameTracker};
    use crate::candidates::NoiseCheckParams;
    use crate::clip::{ClipLevel, SaturationLevel};
    use crate::driver::FrameInput;
    use crate::exposure::ExposureRatio;
    use crate::fused_reference::{FusedReferenceConfig, FusedSpatialMode, run_fused_reference_frame};
    use crate::hot_pixels::HotPixelParams;
    use crate::ledger::{FoldAlignment, FoldPlan, FrameDecision, RestartReason};
    use crate::noise_thresholds::NoiseThresholds;
    use crate::params::{AccumulationLimit, HistorySampler, TemporalParams};
    use crate::plane::{BayerLayout, ClipPlane, GainPlane};
    use crate::spatial::SpatialParams;
    use noise_model::{
        AppliedGain, ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance, NormalizedSignal,
    };

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            let bits = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
            (bits as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gaussian(&mut self) -> f64 {
            let (u1, u2) = (self.next(), self.next());
            (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
        }
    }

    #[test]
    fn effective_averaging_factor_matches_exact_cases() {
        let k_1 = effective_averaging_factor_2d((100, 100), (100, 100)).unwrap();
        assert!((k_1.value() - 1.0).abs() < 1e-12);

        let k_2x2 = effective_averaging_factor_2d((200, 150), (100, 75)).unwrap();
        assert!((k_2x2.value() - 4.0).abs() < 1e-12);

        // OnePlus 11: 2048×1536 -> 1440×1080 (box-filter 1.422×). Наивное s_x*s_y ≈ 2.02, честное K_eff ≈ 3.45!
        let k_screen = effective_averaging_factor_2d((2048, 1536), (1440, 1080)).unwrap();
        assert!(
            (k_screen.value() - 3.45).abs() < 0.08,
            "ожидалось ≈ 3.45, получено {}",
            k_screen.value()
        );
    }

    #[test]
    fn resampled_synthetic_noise_variance_matches_scaled_model_with_vignetting() {
        // Проверяем на 1:1, 2:1 и 1.422:1 (`128×96` -> `90×68` ячеек), с неединичным виньетированием g = 2.4.
        let model = NoiseModel::from_channels([
            ChannelNoise {
                shot: 0.004,
                read: 0.00012,
            },
            ChannelNoise {
                shot: 0.005,
                read: 0.00015,
            },
            ChannelNoise {
                shot: 0.006,
                read: 0.00018,
            },
            ChannelNoise {
                shot: 0.007,
                read: 0.00021,
            },
        ])
        .unwrap();
        let src_w = 256_u32;
        let src_h = 192_u32;
        let src_geom = PlaneGeometry::new(
            PixelSize::new(src_w, src_h),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Bggr,
        )
        .unwrap();
        let gain_val = 2.4_f64;
        let base_signal = 0.18_f64;

        let mut rng = Rng(0xA5A5_1234_5678_9ABC);
        let mut raw_vals = vec![0.0_f32; src_geom.sample_count()];
        for y in 0..src_h {
            for x in 0..src_w {
                let pos = QuadPosition::of_sample(x, y);
                let ch = model.channel(pos);
                let sigma = (ch.shot * base_signal + ch.read).sqrt();
                raw_vals[src_geom.index(x, y)] = (gain_val * (base_signal + sigma * rng.gaussian())) as f32;
            }
        }
        let src_plane = MosaicPlane::new(src_geom, raw_vals).unwrap();
        let crop = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(src_w, src_h),
        };

        for (dst_cw, dst_ch) in [(128_u32, 96_u32), (64, 48), (90, 68)] {
            let resampled =
                resample_mosaic_area_box(&src_plane, crop, (dst_cw, dst_ch), PlaneOrigin { left: 0, top: 0 }).unwrap();
            let k_eff = effective_averaging_factor_2d((src_w / 2, src_h / 2), (dst_cw, dst_ch)).unwrap();
            let scaled = model.scaled_for_averaging(k_eff);

            for pos in QuadPosition::all() {
                let (ox, oy) = ((pos.index() & 1) as u32, ((pos.index() >> 1) & 1) as u32);
                let mut samples = Vec::with_capacity((dst_cw * dst_ch) as usize);
                for cy in 0..dst_ch {
                    for cx in 0..dst_cw {
                        samples.push(f64::from(resampled.value(cx * 2 + ox, cy * 2 + oy)));
                    }
                }
                let mean = samples.iter().sum::<f64>() / samples.len() as f64;
                let measured_var = samples.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (samples.len() - 1) as f64;
                let predicted_var = scaled
                    .variance_after_gain(
                        pos,
                        NormalizedSignal::new(mean).unwrap(),
                        AppliedGain::new(gain_val).unwrap(),
                    )
                    .value();
                let rel_err = (measured_var - predicted_var).abs() / predicted_var;
                assert!(
                    rel_err < 0.08,
                    "dst={dst_cw}x{dst_ch} pos={pos:?}: measured={measured_var:e}, predicted={predicted_var:e}, K={:.3}, err={rel_err:.3}",
                    k_eff.value()
                );
                if dst_cw == 90 {
                    // На 1.422× наивная модель (s_x * s_y ≈ 2.02) ошибалась бы > 40%!
                    let naive_k = SampleAveragingFactor::new((128.0 / 90.0) * (96.0 / 68.0)).unwrap();
                    let naive_var = model
                        .scaled_for_averaging(naive_k)
                        .variance_after_gain(
                            pos,
                            NormalizedSignal::new(mean).unwrap(),
                            AppliedGain::new(gain_val).unwrap(),
                        )
                        .value();
                    assert!((naive_var - measured_var).abs() / measured_var > 0.35);
                }
            }
        }
    }

    #[test]
    fn scaled_denoiser_preserves_mean_and_keeps_more_texture_than_unscaled() {
        let model = NoiseModel::from_channels(
            [ChannelNoise {
                shot: 0.008,
                read: 0.0004,
            }; 4],
        )
        .unwrap();
        let raw_noise = NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        });
        let src_w = 128_u32;
        let src_h = 96_u32;
        let dst_cw = 45_u32;
        let dst_ch = 34_u32;
        let k_eff = effective_averaging_factor_2d((src_w / 2, src_h / 2), (dst_cw, dst_ch)).unwrap();
        let scaled_noise = raw_noise.scaled_for_averaging(k_eff);

        // Текстурный сигнал (тонкая решётка) + шум с чёрным уровнем близким к нулю и середине.
        let src_geom = PlaneGeometry::new(
            PixelSize::new(src_w, src_h),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Bggr,
        )
        .unwrap();
        let make_frame = |seed: u64, base: f64| -> MosaicPlane {
            let mut rng = Rng(seed);
            let mut vals = vec![0.0_f32; src_geom.sample_count()];
            for y in 0..src_h {
                for x in 0..src_w {
                    let stripe = if ((x / 4 + y / 4) & 1) == 0 { 0.025 } else { -0.025 };
                    let sig = (base + stripe).max(0.0);
                    let sigma = (0.008 * sig + 0.0004).sqrt();
                    vals[src_geom.index(x, y)] = (base + stripe + sigma * rng.gaussian()) as f32;
                }
            }
            MosaicPlane::new(src_geom, vals).unwrap()
        };

        let crop = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(src_w, src_h),
        };
        let f0 = resample_mosaic_area_box(
            &make_frame(111, 0.12),
            crop,
            (dst_cw, dst_ch),
            PlaneOrigin { left: 0, top: 0 },
        )
        .unwrap();
        let f1 = resample_mosaic_area_box(
            &make_frame(222, 0.12),
            crop,
            (dst_cw, dst_ch),
            PlaneOrigin { left: 0, top: 0 },
        )
        .unwrap();

        let dst_geom = f0.geometry();
        let gains = GainPlane::unity(*dst_geom);
        let clip = ClipPlane::uniform(*dst_geom, ClipLevel::new(1.0).unwrap());
        let hot_params = HotPixelParams::default();
        let temporal_knobs = NoiseCheckParams::default();
        let temporal_params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let spatial_params = SpatialParams::default();
        let cfg = FusedReferenceConfig {
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            hot_enabled: true,
            hot_params: &hot_params,
            static_map: None,
            temporal_knobs: &temporal_knobs,
            temporal_params: &temporal_params,
            spatial_params: &spatial_params,
            quantize_f16: false,
        };

        let run_pair = |noise: NoiseThresholds| {
            let mut tracker = AnchorFrameTracker::new();
            let r0 = run_fused_reference_frame(
                &FrameInput {
                    mosaic: &f0,
                    gains: &gains,
                    clip: &clip,
                },
                &noise,
                None,
                &mut tracker,
                &FrameDecision::Restart(RestartReason::FirstFrame),
                AlignmentReference::PreviousFrame,
                &cfg,
            )
            .unwrap();
            let NoiseThresholds::Ready(sn) = noise else {
                unreachable!()
            };
            let r1 = run_fused_reference_frame(
                &FrameInput {
                    mosaic: &f1,
                    gains: &gains,
                    clip: &clip,
                },
                &noise,
                Some(&r0.memory),
                &mut tracker,
                &FrameDecision::Fold(FoldPlan {
                    exposure_ratio: ExposureRatio::UNITY,
                    alignment: FoldAlignment::AssumedStatic,
                    noise: sn,
                    skipped_frames: 0,
                }),
                AlignmentReference::PreviousFrame,
                &cfg,
            )
            .unwrap();
            r1.output
        };

        let out_scaled = run_pair(scaled_noise);
        let out_unscaled = run_pair(raw_noise);

        let mean_in = f1.values().iter().sum::<f32>() / f1.values().len() as f32;
        let mean_out = out_scaled.values().iter().sum::<f32>() / out_scaled.values().len() as f32;
        assert!(
            (mean_out - mean_in).abs() < 0.002,
            "среднее сдвинулось: вход={mean_in}, выход={mean_out}"
        );

        let std_of = |plane: &MosaicPlane| -> f32 {
            let m = plane.values().iter().sum::<f32>() / plane.values().len() as f32;
            (plane.values().iter().map(|v| (v - m).powi(2)).sum::<f32>() / plane.values().len() as f32).sqrt()
        };
        assert!(
            std_of(&out_scaled) > std_of(&out_unscaled),
            "без пересчёта σ² шумодав должен переглаживать фактуру сильнее: scaled={}, unscaled={}",
            std_of(&out_scaled),
            std_of(&out_unscaled)
        );
    }

    #[test]
    fn unavailable_noise_thresholds_remain_unavailable_after_scaling() {
        let factor = effective_averaging_factor_2d((2048, 1536), (1440, 1080)).unwrap();
        let unavail = NoiseThresholds::Unavailable(noise_model::NoModelReason::ProfileAbsent);
        assert_eq!(unavail.scaled_for_averaging(factor), unavail);
    }

    #[test]
    fn motion_scaling_maps_sensor_translation_to_preview_coordinates_and_scales_tolerance() {
        let sensor_shift = TargetToReference {
            matrix: [[1.0, 0.0, 14.2], [0.0, 1.0, -7.1], [0.0, 0.0, 1.0]],
        };
        let crop_origin = PlaneOrigin { left: 100, top: 200 };
        let scale_x = 2048.0 / 1440.0;
        let scale_y = 1536.0 / 1080.0;
        let t_prev = scale_motion_to_preview(&sensor_shift, crop_origin, scale_x, scale_y);

        let p = PlanePoint::sample_centre(120, 80);
        let mapped_p = t_prev.map(p).unwrap();
        let sensor_p = preview_point_to_sensor(p, crop_origin, scale_x, scale_y);
        let expected_sensor = PlanePoint {
            x: sensor_p.x + 14.2,
            y: sensor_p.y - 7.1,
        };
        let actual_sensor = preview_point_to_sensor(mapped_p, crop_origin, scale_x, scale_y);
        assert!((actual_sensor.x - expected_sensor.x).abs() < 1e-9);
        assert!((actual_sensor.y - expected_sensor.y).abs() < 1e-9);

        let err_prev = scale_expected_error_to_preview(PixelDistance(0.6), scale_x, scale_y);
        let tol_prev = scale_alignment_tolerance_to_preview(AlignmentTolerance::DEFAULT, scale_x, scale_y).unwrap();
        assert!(tol_prev.admits(err_prev));
        let bad_prev = scale_alignment_tolerance_to_preview(AlignmentTolerance::DEFAULT, scale_x, scale_y).unwrap();
        assert!(!bad_prev.admits(scale_expected_error_to_preview(PixelDistance(0.61), scale_x, scale_y)));
    }
}
