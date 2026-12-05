//! Сводные тесты поведения и общих инвариантов выбранных пространственных вариантов (`Bilateral`, `ChromaOnlyHalfRes`).

use camera_contract::geometry::PixelSize;
use noise_model::{ChannelNoise, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use crate::SensorSaturation;
use crate::anchored::ByteCount;
use crate::driver::FrameInput;
use crate::noise_thresholds::NoiseThresholds;
use crate::plane::{BayerLayout, ClipPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};

use super::count_input::{SpatialBypassReason, SpatialCountInput, SpatialCountKind, SpatialOutcome};
use super::params::{ChromaStrength, FreshBoost, LumaStrength, SpatialParams};
use super::{SpatialVariant, run_spatial_frame};

const ALL_VARIANTS: [SpatialVariant; 2] = [SpatialVariant::Bilateral, SpatialVariant::ChromaOnlyHalfRes];

fn test_noise() -> NoiseModel {
    NoiseModel::from_channels([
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
    .unwrap()
}

fn ready_thresholds() -> NoiseThresholds {
    NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model: test_noise(),
        provenance: NoiseModelProvenance::PhoneProfile,
    })
}

fn deterministic_gaussian(state: &mut u64) -> f64 {
    let mut next = || -> f64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        ((z >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    };
    let u1 = next();
    let u2 = next();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

fn make_frame_parts(w: u32, h: u32) -> (PlaneGeometry, GainPlane, ClipPlane) {
    let geom = PlaneGeometry::new(PixelSize::new(w, h), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Bggr).unwrap();
    let gains = GainPlane::new(geom, &vec![1.5_f32; geom.sample_count()]).unwrap();
    let clip = ClipPlane::new(geom, &vec![1.0_f32; geom.sample_count()]).unwrap();
    (geom, gains, clip)
}

fn std_dev(vals: &[f32]) -> f64 {
    let mean = vals.iter().map(|&v| f64::from(v)).sum::<f64>() / vals.len() as f64;
    let var = vals
        .iter()
        .map(|&v| {
            let d = f64::from(v) - mean;
            d * d
        })
        .sum::<f64>()
        / vals.len() as f64;
    var.sqrt()
}

#[test]
fn flat_field_near_black_has_zero_bias_and_reduces_noise_across_all_candidates() {
    let (w, h) = (64_u32, 64_u32);
    let (geom, gains, clip) = make_frame_parts(w, h);
    let mut rng = 0x1234_5678_9abc_def0_u64;
    // Шум около чёрного: половина отсчётов отрицательна (инвариант 1).
    let sigma = 0.01_f32;
    let values: Vec<f32> = (0..geom.sample_count())
        .map(|_| sigma * deterministic_gaussian(&mut rng) as f32)
        .collect();
    let neg_values: Vec<f32> = values.iter().map(|&v| -v).collect();
    let mean_in: f64 = values.iter().map(|&v| f64::from(v)).sum::<f64>() / values.len() as f64;
    let std_in = std_dev(&values);
    let plane = MosaicPlane::new(geom, values).unwrap();
    let neg_plane = MosaicPlane::new(geom, neg_values).unwrap();
    let noise = ready_thresholds();
    let params = SpatialParams::default();

    for variant in ALL_VARIANTS {
        let (out, outcome) = run_spatial_frame(
            variant,
            &FrameInput {
                mosaic: &plane,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::SingleFrame,
            &params,
        )
        .unwrap();
        let (neg_out, _) = run_spatial_frame(
            variant,
            &FrameInput {
                mosaic: &neg_plane,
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
        // Точная нечётная симметрия около 0 -> ансамблевое смещение равно нулю!
        let odd_residual_dn = out
            .values()
            .iter()
            .zip(neg_out.values())
            .map(|(&a, &b)| f64::from(a + b).abs() * 1024.0)
            .fold(0.0_f64, f64::max);
        assert!(
            odd_residual_dn < 1e-3,
            "{variant:?}: нарушение симметрии около чёрного: {odd_residual_dn:.6} DN"
        );
        let mean_out: f64 = out.values().iter().map(|&v| f64::from(v)).sum::<f64>() / out.values().len() as f64;
        let std_out = std_dev(out.values());
        let bias_dn = (mean_out - mean_in).abs() * 1024.0;
        assert!(
            bias_dn < 0.25,
            "{variant:?}: конечная выборка сдвиг чёрного {bias_dn:.4} DN >= 0.25 DN"
        );
        match variant {
            SpatialVariant::Bilateral => {
                assert!(
                    std_out < std_in * 0.6,
                    "{variant:?}: шум упал недостаточно: std_in={std_in:.5} -> std_out={std_out:.5}"
                );
            }
            SpatialVariant::ChromaOnlyHalfRes => {
                // Smart Chroma при n_eff = 1.0 подавляет цветной шум (R - B) и снижает шум яркости.
                let mut chroma_in = Vec::new();
                let mut chroma_out = Vec::new();
                for cy in 0..(h / 2) {
                    for cx in 0..(w / 2) {
                        let (x, y) = (cx * 2, cy * 2);
                        chroma_in.push(plane.value(x + 1, y + 1) - plane.value(x, y));
                        chroma_out.push(out.value(x + 1, y + 1) - out.value(x, y));
                    }
                }
                let c_in = std_dev(&chroma_in);
                let c_out = std_dev(&chroma_out);
                assert!(
                    c_out < c_in * 0.6,
                    "{variant:?}: цветной шум упал недостаточно: {c_in:.5} -> {c_out:.5}"
                );
                assert!(
                    std_out < std_in * 0.85,
                    "{variant:?}: яркостный шум при n_eff=1.0 должен снижаться: {std_in:.5} -> {std_out:.5}"
                );
                // На накопленном фоне (n_eff = 3.0) зелёные G1/G2 остаются нетронутыми бит в бит.
                let counts_n3 = vec![ByteCount::encode(3.0, SensorSaturation::Unsaturated); (w / 2 * h / 2) as usize];
                let (out_n3, _) = run_spatial_frame(
                    variant,
                    &FrameInput {
                        mosaic: &plane,
                        gains: &gains,
                        clip: &clip,
                    },
                    &noise,
                    SpatialCountInput::CellByteCounts {
                        counts: &counts_n3,
                        cell_width: w / 2,
                        cell_height: h / 2,
                    },
                    &SpatialParams::default(),
                )
                .unwrap();
                for cy in 0..(h / 2) {
                    for cx in 0..(w / 2) {
                        let (x, y) = (cx * 2, cy * 2);
                        assert_eq!(out_n3.value(x + 1, y).to_bits(), plane.value(x + 1, y).to_bits());
                        assert_eq!(out_n3.value(x, y + 1).to_bits(), plane.value(x, y + 1).to_bits());
                    }
                }
            }
        }
    }
}

#[test]
fn count_map_modulates_denoising_and_all_zeros_matches_single_frame() {
    let (w, h) = (48_u32, 32_u32);
    let (geom, gains, clip) = make_frame_parts(w, h);
    let cw = (w / 2) as usize;
    let ch = (h / 2) as usize;
    let mut rng = 0xfeed_face_u64;
    let values: Vec<f32> = (0..geom.sample_count())
        .map(|_| 0.06 + 0.009 * deterministic_gaussian(&mut rng) as f32)
        .collect();
    let plane = MosaicPlane::new(geom, values.clone()).unwrap();
    let noise = ready_thresholds();
    let params = SpatialParams {
        luma_strength: LumaStrength::new(1.5).unwrap(),
        chroma_strength: ChromaStrength::new(3.0).unwrap(),
        fresh_boost: FreshBoost::new(2.0).unwrap(),
        ..SpatialParams::default()
    };

    let input = FrameInput {
        mosaic: &plane,
        gains: &gains,
        clip: &clip,
    };

    // Карта из нулей («памяти нет») обязана давать тот же ответ, что и `SingleFrame`.
    let zeros = vec![0u8; cw * ch];
    // Карта «слева N=1 свежая область, справа N=16 накопленная область».
    let fresh_byte = ByteCount::encode(1.0, SensorSaturation::Unsaturated);
    let acc_byte = ByteCount::encode(16.0, SensorSaturation::Unsaturated);
    let mut split_map = vec![0u8; cw * ch];
    for cy in 0..ch {
        for cx in 0..cw {
            split_map[cy * cw + cx] = if cx < cw / 2 { fresh_byte } else { acc_byte };
        }
    }

    for variant in ALL_VARIANTS {
        let (out_single, _) =
            run_spatial_frame(variant, &input, &noise, SpatialCountInput::SingleFrame, &params).unwrap();
        let (out_zeros, outcome_zeros) = run_spatial_frame(
            variant,
            &input,
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &zeros,
                cell_width: cw as u32,
                cell_height: ch as u32,
            },
            &params,
        )
        .unwrap();
        assert_eq!(
            outcome_zeros,
            SpatialOutcome::Applied {
                count_source: SpatialCountKind::AccumulationMap
            }
        );
        for (a, b) in out_single.values().iter().zip(out_zeros.values()) {
            assert!(
                (a - b).abs() < 1e-6,
                "{variant:?}: zeros count != SingleFrame ({a} vs {b})"
            );
        }

        let (out_split, _) = run_spatial_frame(
            variant,
            &input,
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &split_map,
                cell_width: cw as u32,
                cell_height: ch as u32,
            },
            &params,
        )
        .unwrap();

        // Считаем СКО по внутренним отсчётам (для ChromaOnlyHalfRes — по цветоразности R - B).
        let mut fresh_vals = Vec::new();
        let mut acc_vals = Vec::new();
        match variant {
            SpatialVariant::Bilateral => {
                for y in 4..(h - 4) {
                    for x in 4..(w / 2 - 4) {
                        fresh_vals.push(out_split.value(x, y));
                    }
                    for x in (w / 2 + 4)..(w - 4) {
                        acc_vals.push(out_split.value(x, y));
                    }
                }
            }
            SpatialVariant::ChromaOnlyHalfRes => {
                for cy in 2..(ch as u32 - 2) {
                    for cx in 2..(cw as u32 / 2 - 2) {
                        fresh_vals.push(out_split.value(cx * 2 + 1, cy * 2 + 1) - out_split.value(cx * 2, cy * 2));
                    }
                    for cx in (cw as u32 / 2 + 2)..(cw as u32 - 2) {
                        acc_vals.push(out_split.value(cx * 2 + 1, cy * 2 + 1) - out_split.value(cx * 2, cy * 2));
                    }
                }
            }
        }
        let std_fresh = std_dev(&fresh_vals);
        let std_acc = std_dev(&acc_vals);
        assert!(
            std_fresh < std_acc * 0.85,
            "{variant:?}: свежая зона N=1 (std={std_fresh:.5}) должна чиститься сильнее накопленной N=16 (std={std_acc:.5})"
        );
    }
}

#[test]
fn missing_model_missing_count_map_and_zero_strength_bypass_bit_exact() {
    let (w, h) = (16_u32, 16_u32);
    let (geom, gains, clip) = make_frame_parts(w, h);
    let values: Vec<f32> = (0..geom.sample_count()).map(|i| 0.05 + 0.001 * i as f32).collect();
    let plane = MosaicPlane::new(geom, values.clone()).unwrap();
    let input = FrameInput {
        mosaic: &plane,
        gains: &gains,
        clip: &clip,
    };
    let ready = ready_thresholds();
    let no_model = NoiseThresholds::from_outcome(NoiseModelOutcome::Unavailable(NoModelReason::ProfileAbsent));
    let zero_params = SpatialParams {
        luma_strength: LumaStrength::new(0.0).unwrap(),
        chroma_strength: ChromaStrength::new(0.0).unwrap(),
        ..SpatialParams::default()
    };

    for variant in ALL_VARIANTS {
        let (o1, r1) = run_spatial_frame(
            variant,
            &input,
            &no_model,
            SpatialCountInput::SingleFrame,
            &SpatialParams::default(),
        )
        .unwrap();
        assert_eq!(
            r1,
            SpatialOutcome::Bypassed(SpatialBypassReason::NoNoiseModel(NoModelReason::ProfileAbsent))
        );
        assert_eq!(o1.values(), values.as_slice());

        let (o2, r2) = run_spatial_frame(
            variant,
            &input,
            &ready,
            SpatialCountInput::Missing,
            &SpatialParams::default(),
        )
        .unwrap();
        assert_eq!(r2, SpatialOutcome::Bypassed(SpatialBypassReason::NoCountMap));
        assert_eq!(o2.values(), values.as_slice());

        let (o3, r3) =
            run_spatial_frame(variant, &input, &ready, SpatialCountInput::SingleFrame, &zero_params).unwrap();
        assert_eq!(r3, SpatialOutcome::Bypassed(SpatialBypassReason::ZeroStrength));
        assert_eq!(o3.values(), values.as_slice());
    }
}
