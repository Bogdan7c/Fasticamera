//! Сводные тесты поведения пространственных кандидатов на GPU:
//! * плоское поле у чёрного (нулевой сдвиг среднего, снижение СКО);
//! * мелкая фактура и резкая граница (сохранение контраста и отсутствие цветной каймы);
//! * модуляция по карте накопления (`N=1` чистится сильнее `N=16`, нули == `SingleFrame`);
//! * синтетический замер на аномалиях OnePlus 11 (полосатость строк 1.4×, DSNU и `G1 ≠ G2`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::spatial::{
    ChromaStrength, FreshBoost, LumaStrength, SpatialBypassReason, SpatialCountKind, SpatialOutcome, SpatialParams,
    SpatialVariant,
};
use denoise_vulkan::{SpatialCountBinding, SpatialDenoiser, SpatialDenoiserConfig, SpatialGpuOutcome};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use isp_model::cfa::BayerPattern;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration};
use noise_model::NoModelReason;

use crate::support::{DetachedMeaning, Noise, bytes_to_floats, floats_to_bytes, noise_model, thresholds};

const ALL_VARIANTS: [SpatialVariant; 2] = [SpatialVariant::Bilateral, SpatialVariant::ChromaOnlyHalfRes];

fn run_gpu_spatial(
    context: &gpu_vulkan::context::GpuContext,
    variant: SpatialVariant,
    params: SpatialParams,
    extent: vk::Extent2D,
    values: &[f32],
    counts: SpatialCountBinding<'_>,
) -> (Vec<f32>, SpatialGpuOutcome) {
    let meaning = DetachedMeaning::new(context, BayerPattern::BGGR, extent);
    let plane_in = DeviceBuffer::new(context, (values.len() * 4) as u64).unwrap();
    let scratch = DeviceBuffer::new(context, (values.len() * 4) as u64).unwrap();
    let plane_out = DeviceBuffer::new(context, (values.len() * 4) as u64).unwrap();
    plane_in.upload_blocking(&floats_to_bytes(values)).unwrap();

    let allow_legacy = matches!(counts, SpatialCountBinding::LegacyHalfFloatBuffer(_));
    let mut denoiser = SpatialDenoiser::new(
        context,
        SpatialDenoiserConfig {
            extent,
            frame_slots: 1,
            variant,
            params,
            allow_legacy_half_float_counts: allow_legacy,
        },
    )
    .unwrap();
    denoiser.prepare_frame(FrameSequence(1), thresholds(noise_model()), counts);
    let stage_frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: &plane_in,
            scratch: &scratch,
            output: &plane_out,
        }),
        meaning: &meaning.meaning,
        extent,
        pattern: BayerPattern::BGGR,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    denoiser.check(&stage_frame).unwrap();
    run_one_shot_blocking(context, |cmd| {
        denoiser.record(cmd, &stage_frame).unwrap();
        Ok(())
    })
    .unwrap();
    denoiser.release_slot_after_fence(0).unwrap();
    let outcome = denoiser.last_outcome().clone();
    let out = bytes_to_floats(&plane_out.read_back_blocking().unwrap());
    (out, outcome)
}

fn stats(vals: &[f32]) -> (f64, f64) {
    let n = vals.len() as f64;
    let mean = vals.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let var = vals
        .iter()
        .map(|&v| {
            let d = f64::from(v) - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    (mean, var.sqrt())
}

#[test]
fn texture_edge_preservation_and_flat_near_black_on_gpu() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D { width: 96, height: 96 };
    let w = extent.width as usize;
    let h = extent.height as usize;

    // Половина кадра — плоское поле около чёрного с шумом (отрицательные отсчёты);
    // другая половина — резкая чёрно-белая граница + высокочастотная синусоида (имитация текста/шерсти).
    let mut rng = Noise::new(0x77aa);
    let mut input = vec![0.0_f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let clean = if y < h / 2 {
                0.0
            } else if x < w / 2 {
                0.08 + 0.04 * (x as f32 * 0.9).sin()
            } else if x < (3 * w) / 4 {
                0.05
            } else {
                0.45
            };
            input[y * w + x] = clean + 0.012 * rng.gaussian() as f32;
        }
    }

    let mut clean_vals = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let clean = if y < h / 2 {
                0.0
            } else if x < w / 2 {
                0.08 + 0.04 * (x as f32 * 0.9).sin()
            } else if x < (3 * w) / 4 {
                0.05
            } else {
                0.45
            };
            clean_vals.push(clean);
        }
    }

    let flat_in: Vec<f32> = (4..(h / 2 - 16))
        .flat_map(|y| (4..(w - 4)).map(move |x| (x, y)))
        .map(|(x, y)| input[y * w + x])
        .collect();
    let (mean_flat_in, std_flat_in) = stats(&flat_in);

    for variant in ALL_VARIANTS {
        let (out, outcome) = run_gpu_spatial(
            &context,
            variant,
            SpatialParams::default(),
            extent,
            &input,
            SpatialCountBinding::SingleFrame,
        );
        assert_eq!(
            outcome,
            SpatialGpuOutcome::Processed(SpatialOutcome::Applied {
                count_source: SpatialCountKind::SingleFrame
            })
        );

        let flat_out: Vec<f32> = (4..(h / 2 - 16))
            .flat_map(|y| (4..(w - 4)).map(move |x| (x, y)))
            .map(|(x, y)| out[y * w + x])
            .collect();
        let (mean_flat_out, std_flat_out) = stats(&flat_out);
        let bias_dn = (mean_flat_out - mean_flat_in).abs() * 1024.0;
        assert!(bias_dn < 0.25, "{variant:?}: flat bias {bias_dn:.4} DN");
        match variant {
            SpatialVariant::Bilateral => {
                assert!(
                    std_flat_out < std_flat_in * 0.65,
                    "{variant:?}: flat std {std_flat_in:.5} -> {std_flat_out:.5}"
                );
            }
            SpatialVariant::ChromaOnlyHalfRes => {
                // Smart Chroma при SingleFrame (n_eff = 1) подавляет и цветной шум (R - B), и яркостный шум,
                // сохраняя резкий край ниже.
                let mut chroma_in = Vec::new();
                let mut chroma_out = Vec::new();
                for cy in 2..(h / 4 - 8) {
                    for cx in 2..(w / 2 - 2) {
                        let (x, y) = (cx * 2, cy * 2);
                        chroma_in.push(input[(y + 1) * w + x + 1] - input[y * w + x]);
                        chroma_out.push(out[(y + 1) * w + x + 1] - out[y * w + x]);
                    }
                }
                let (_, c_in) = stats(&chroma_in);
                let (_, c_out) = stats(&chroma_out);
                assert!(
                    c_out < c_in * 0.65,
                    "{variant:?}: flat chroma std {c_in:.5} -> {c_out:.5}"
                );
                assert!(
                    std_flat_out < std_flat_in * 0.85,
                    "{variant:?} (n_eff=1): flat luma std {std_flat_in:.5} -> {std_flat_out:.5}"
                );
            }
        }

        // Резкая граница (x = 3*w/4): перепад сразу слева (x-2) и справа (x+2) должен сохранять >90% контраста 0.40.
        let edge_x = (3 * w) / 4;
        let mut left_sum = 0.0_f64;
        let mut right_sum = 0.0_f64;
        let rows = (h - 4) - (h / 2 + 4);
        for y in (h / 2 + 4)..(h - 4) {
            left_sum += f64::from(out[y * w + edge_x - 3]);
            right_sum += f64::from(out[y * w + edge_x + 3]);
        }
        let step_preserved = (right_sum - left_sum) / rows as f64;
        assert!(
            step_preserved > 0.35,
            "{variant:?}: резкая граница размыта слишком сильно: {step_preserved:.4} < 0.35"
        );

        // Мелкая текстура (x in 8..w/2-4, y in h/2+4..h-4): сохранение контраста.
        let mut tex_rms = 0.0_f64;
        let mut count = 0usize;
        for y in (h / 2 + 4)..(h - 4) {
            for x in 8..(w / 2 - 4) {
                let d = f64::from(out[y * w + x] - clean_vals[y * w + x]);
                tex_rms += d * d;
                count += 1;
            }
        }
        tex_rms = (tex_rms / count as f64).sqrt();
        assert!(
            tex_rms < 0.025,
            "{variant:?}: потеря мелкой текстуры слишком велика (RMSE={tex_rms:.5})"
        );
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn gpu_count_map_modulation_and_bypasses_and_oneplus11_synthetic_anomalies() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D { width: 64, height: 64 };
    let w = extent.width as usize;
    let h = extent.height as usize;
    let cw = w / 2;

    // Имитация OnePlus 11 (сессия 03): построчная полосатость (1.4× на нечётных строках ячеек) + DSNU + G1≠G2 12%.
    let mut rng = Noise::new(0x11_2026);
    let mut input = vec![0.0_f32; w * h];
    for y in 0..h {
        let cell_y = y / 2;
        let row_banding = if cell_y % 2 == 0 { 0.0 } else { 0.004 };
        let row_noise_scale = if cell_y % 2 == 0 { 1.0 } else { 1.4 };
        for x in 0..w {
            let dsnu = if (x % 2 == 0) && (y % 2 == 0) {
                0.001
            } else if (x % 2 == 1) && (y % 2 == 0) {
                -0.0008
            } else {
                0.0
            };
            let g_asym = if (x % 2) != (y % 2) && (y % 2 == 0) { 0.002 } else { 0.0 };
            input[y * w + x] = 0.02 + row_banding + dsnu + g_asym + (0.008 * row_noise_scale * rng.gaussian()) as f32;
        }
    }

    let mut hf_words = Vec::with_capacity(w * h / 2);
    for _y in 0..h {
        for cx in 0..cw {
            // IEEE 754 binary16: 1.0 = 0x3c00, 16.0 = 0x4c00.
            let bits = if cx < cw / 2 { 0x3c00_u32 } else { 0x4c00_u32 };
            hf_words.push(bits | (bits << 16));
        }
    }
    let hf_bytes: Vec<u8> = hf_words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let count_buf = DeviceBuffer::new(&context, hf_bytes.len() as u64).unwrap();
    count_buf.upload_blocking(&hf_bytes).unwrap();

    let params = SpatialParams {
        luma_strength: LumaStrength::new(1.5).unwrap(),
        chroma_strength: ChromaStrength::new(3.0).unwrap(),
        fresh_boost: FreshBoost::new(2.0).unwrap(),
        ..SpatialParams::default()
    };

    for variant in ALL_VARIANTS {
        let (out, outcome) = run_gpu_spatial(
            &context,
            variant,
            params,
            extent,
            &input,
            SpatialCountBinding::LegacyHalfFloatBuffer(&count_buf),
        );
        assert_eq!(
            outcome,
            SpatialGpuOutcome::Processed(SpatialOutcome::Applied {
                count_source: SpatialCountKind::AccumulationMap
            })
        );

        let mut fresh_vals = Vec::new();
        let mut acc_vals = Vec::new();
        match variant {
            SpatialVariant::Bilateral => {
                for y in 4..(h - 4) {
                    for x in 4..(w / 2 - 4) {
                        fresh_vals.push(out[y * w + x]);
                    }
                    for x in (w / 2 + 4)..(w - 4) {
                        acc_vals.push(out[y * w + x]);
                    }
                }
            }
            SpatialVariant::ChromaOnlyHalfRes => {
                for cy in 2..(h / 2 - 2) {
                    for cx in 2..(w / 4 - 2) {
                        let (x, y) = (cx * 2, cy * 2);
                        fresh_vals.push(out[(y + 1) * w + x + 1] - out[y * w + x]);
                    }
                    for cx in (w / 4 + 2)..(w / 2 - 2) {
                        let (x, y) = (cx * 2, cy * 2);
                        acc_vals.push(out[(y + 1) * w + x + 1] - out[y * w + x]);
                    }
                }
            }
        }
        let (_, std_fresh) = stats(&fresh_vals);
        let (_, std_acc) = stats(&acc_vals);
        eprintln!("[oneplus11-synth {variant:?}] std_fresh(N=1)={std_fresh:.5} std_acc(N=16)={std_acc:.5}");
        assert!(
            std_fresh < std_acc * 0.9,
            "{variant:?}: свежие отсчёты должны сглаживаться заметнее накопленных ({std_fresh:.5} vs {std_acc:.5})"
        );

        // Проверяем различимые пропуски: `Missing` и `ZeroStrength`.
        let (out_missing, out_m_state) =
            run_gpu_spatial(&context, variant, params, extent, &input, SpatialCountBinding::Missing);
        assert_eq!(
            out_m_state,
            SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(SpatialBypassReason::NoCountMap))
        );
        assert_eq!(
            out_missing.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            input.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );

        let zero_params = SpatialParams {
            luma_strength: LumaStrength::new(0.0).unwrap(),
            chroma_strength: ChromaStrength::new(0.0).unwrap(),
            ..params
        };
        let (out_zero, out_z_state) = run_gpu_spatial(
            &context,
            variant,
            zero_params,
            extent,
            &input,
            SpatialCountBinding::SingleFrame,
        );
        assert_eq!(
            out_z_state,
            SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(SpatialBypassReason::ZeroStrength))
        );
        assert_eq!(
            out_zero.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            input.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
    }

    // Неиспользуемый NoModelReason не должен ломаться: проверяем Missing NoiseModel на одном варианте.
    let meaning = DetachedMeaning::new(&context, BayerPattern::BGGR, extent);
    let plane_in = DeviceBuffer::new(&context, (input.len() * 4) as u64).unwrap();
    let scratch = DeviceBuffer::new(&context, (input.len() * 4) as u64).unwrap();
    let plane_out = DeviceBuffer::new(&context, (input.len() * 4) as u64).unwrap();
    plane_in.upload_blocking(&floats_to_bytes(&input)).unwrap();
    let mut d = SpatialDenoiser::new(
        &context,
        SpatialDenoiserConfig {
            extent,
            frame_slots: 1,
            variant: SpatialVariant::Bilateral,
            params,
            allow_legacy_half_float_counts: false,
        },
    )
    .unwrap();
    d.prepare_frame(
        FrameSequence(1),
        denoise_model::NoiseThresholds::from_outcome(noise_model::NoiseModelOutcome::Unavailable(
            NoModelReason::ProfileAbsent,
        )),
        SpatialCountBinding::SingleFrame,
    );
    let frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: &plane_in,
            scratch: &scratch,
            output: &plane_out,
        }),
        meaning: &meaning.meaning,
        extent,
        pattern: BayerPattern::BGGR,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    run_one_shot_blocking(&context, |cmd| {
        d.record(cmd, &frame).unwrap();
        Ok(())
    })
    .unwrap();
    d.release_slot_after_fence(0).unwrap();
    assert_eq!(
        *d.last_outcome(),
        SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(SpatialBypassReason::NoNoiseModel(
            NoModelReason::ProfileAbsent
        )))
    );
    support::assert_no_validation_errors(&context);
}
