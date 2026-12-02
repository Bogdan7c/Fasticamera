//! Паритет GPU ↔ CPU, жизненный цикл и учёт памяти кандидата 3 пространственного слоя (`Bilateral`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use denoise_model::anchored::ByteCount;
use denoise_model::spatial::{
    ChromaStrength, DetailPreserve, FreshBoost, LumaStrength, ShadowBoost, SpatialBypassReason, SpatialCountInput,
    SpatialCountKind, SpatialOutcome, SpatialParams, SpatialShadowLevel, SpatialVariant, run_spatial_frame,
};
use denoise_model::{
    BayerLayout, ClipPlane, FrameAlignment, FrameInput, GainPlane, HistorySampler, MemoryForm, MosaicPlane,
    NoiseCheckParams, NoiseThresholds, PlaneGeometry, PlaneOrigin, TemporalVariant,
};
use denoise_vulkan::{
    SpatialCountBinding, SpatialCreateError, SpatialDenoiser, SpatialDenoiserConfig, SpatialGpuOutcome, SpatialRefusal,
    TemporalDenoiser, TemporalDenoiserConfig, TemporalFrameFacts,
};
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration,
};
use noise_model::NoModelReason;

use crate::support::{
    DetachedMeaning, LAYOUTS, Noise, Shading, bytes_to_floats, exposure, floats_to_bytes, noise_model, shift, stream,
    temporal_params, thresholds,
};

// Не кратно 32: проверяет неполные крайние рабочие группы 16×16 ячеек (26×22 ячеек) и барьер тайла 20×20.
const WIDTH: u32 = 52;
const HEIGHT: u32 = 44;

#[inline]
fn idx(x: u32, y: u32) -> usize {
    (y * WIDTH + x) as usize
}

/// Упаковать `f32` в IEEE 754 binary16 (для проверки адаптера `LegacyHalfFloatBuffer → ByteStorageImage`).
fn f32_to_f16_bits(value: f32) -> u16 {
    if value == 0.0 {
        return 0;
    }
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mantissa = (bits & 0x007f_ffff) >> 13;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((exp as u16) << 10) | (mantissa as u16)
    }
}

fn bilateral_config(extent: vk::Extent2D, allow_legacy: bool) -> SpatialDenoiserConfig {
    SpatialDenoiserConfig {
        extent,
        frame_slots: 2,
        variant: SpatialVariant::Bilateral,
        params: SpatialParams::default(),
        allow_legacy_half_float_counts: allow_legacy,
    }
}

fn build_gains_and_clips(meaning: &DetachedMeaning, geom: PlaneGeometry) -> (GainPlane, ClipPlane) {
    let mf = meaning.meaning.facts();
    let gain_vals: Vec<f32> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| mf.sample_gain(x, y)))
        .collect();
    let clip_vals: Vec<f32> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| mf.clip_level(x, y)))
        .collect();
    (
        GainPlane::new(geom, &gain_vals).unwrap(),
        ClipPlane::new(geom, &clip_vals).unwrap(),
    )
}

fn build_test_frame(geom: PlaneGeometry, clip: &ClipPlane, seed: u64) -> Vec<f32> {
    let mut rng = Noise::new(seed);
    let mut values = vec![0.0_f32; geom.sample_count()];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            // Околочёрные отрицательные значения слева сверху, контрастная ступенька по центру, шум по всему кадру.
            let base = if x < 16 && y < 16 {
                -0.004
            } else if x < WIDTH / 2 {
                0.08 + 0.015 * ((x as f32 * 0.2).sin())
            } else {
                0.42
            };
            values[idx(x, y)] = base + 0.007 * rng.gaussian() as f32;
        }
    }
    // Яркие обрезанные отсчёты (внутри и на границе кадра) — обязаны сохраниться бит-в-бит.
    for &(px, py) in &[(0, 0), (1, 0), (10, 10), (11, 11), (WIDTH - 2, HEIGHT - 1)] {
        values[idx(px, py)] = clip.level(px, py).level() + 0.05;
    }
    values
}

fn run_gpu_bilateral(
    context: &gpu_vulkan::context::GpuContext,
    denoiser: &mut SpatialDenoiser,
    meaning: &DetachedMeaning,
    plane_in: &DeviceBuffer,
    scratch: &DeviceBuffer,
    plane_out: &DeviceBuffer,
    extent: vk::Extent2D,
    pattern: BayerPattern,
    slot: usize,
    seq: u64,
    values: &[f32],
    noise: NoiseThresholds,
    counts: SpatialCountBinding<'_>,
) -> Vec<f32> {
    plane_in.upload_blocking(&floats_to_bytes(values)).unwrap();
    let garbage = vec![0xff_u8; values.len() * 4];
    plane_out.upload_blocking(&garbage).unwrap();
    denoiser.prepare_frame(FrameSequence(seq), noise, counts);
    let stage_frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: plane_in,
            scratch,
            output: plane_out,
        }),
        meaning: &meaning.meaning,
        extent,
        pattern,
        frame_slot: slot,
        stream: StreamGeneration(1),
        sequence: seq,
    };
    denoiser.check(&stage_frame).unwrap();
    run_one_shot_blocking(context, |cmd| {
        denoiser.record(cmd, &stage_frame).unwrap();
        Ok(())
    })
    .unwrap();
    denoiser.release_slot_after_fence(slot).unwrap();
    bytes_to_floats(&plane_out.read_back_blocking().unwrap())
}

fn assert_gpu_matches_cpu(label: &str, gpu: &[f32], cpu: &MosaicPlane, input: &[f32], clip: &ClipPlane) {
    let mut max_diff = 0.0_f32;
    let cpu_vals = cpu.values();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let i = idx(x, y);
            let g = gpu[i];
            let c = cpu_vals[i];
            assert!(g.is_finite() && c.is_finite(), "{label} ({x},{y}): NaN/Inf g={g} c={c}");
            let diff = (g - c).abs();
            max_diff = max_diff.max(diff);
            assert!(diff < 1e-4, "{label} ({x},{y}): gpu={g} cpu={c} diff={diff}");
            if input[i] >= clip.level(x, y).level() {
                assert_eq!(
                    g.to_bits(),
                    input[i].to_bits(),
                    "{label} ({x},{y}): обрезанный отсчёт изменён"
                );
            }
        }
    }
    assert!(max_diff < 1e-4, "{label}: max_diff={max_diff}");
}

#[test]
fn bilateral_lifecycle_zero_intermediate_memory_and_refusals() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };

    let before_err = context.live_objects();
    let odd = SpatialDenoiser::new(
        &context,
        bilateral_config(vk::Extent2D { width: 33, height: 32 }, false),
    );
    assert!(matches!(odd, Err(SpatialCreateError::Extent(_))));
    assert_eq!(context.live_objects(), before_err);

    let mut denoiser = SpatialDenoiser::new(&context, bilateral_config(extent, false)).unwrap();
    let mem = denoiser.memory_bytes();
    assert_eq!(
        mem.intermediate_images, 0,
        "у Bilateral должно быть 0 промежуточных картинок"
    );
    assert_eq!(mem.count_adapter_image, 0);
    assert_eq!(denoiser.access(), MosaicStageAccess::ReadNeighbours);
    assert_eq!(*denoiser.last_outcome(), SpatialGpuOutcome::NoFrameYet);

    let meaning = DetachedMeaning::new(&context, BayerPattern::RGGB, extent);
    let plane_in = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let scratch = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let plane_out = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();

    let frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: &plane_in,
            scratch: &scratch,
            output: &plane_out,
        }),
        meaning: &meaning.meaning,
        extent,
        pattern: BayerPattern::RGGB,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    assert_eq!(denoiser.refusal_for(&frame), Err(SpatialRefusal::FactsMissing));

    denoiser.prepare_frame(
        FrameSequence(2),
        thresholds(noise_model()),
        SpatialCountBinding::SingleFrame,
    );
    assert_eq!(
        denoiser.refusal_for(&frame),
        Err(SpatialRefusal::FactsForAnotherFrame { prepared: 2, frame: 1 })
    );

    let bad_img = ByteStorageImage::new(&context, vk::Extent2D { width: 4, height: 4 }).unwrap();
    denoiser.prepare_frame(
        FrameSequence(1),
        thresholds(noise_model()),
        SpatialCountBinding::CellByteImage(&bad_img),
    );
    assert_eq!(
        denoiser.refusal_for(&frame),
        Err(SpatialRefusal::CountImageExtentMismatch {
            expected: (WIDTH / 2, HEIGHT / 2),
            actual: (4, 4),
        })
    );

    let legacy_buf = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 2)).unwrap();
    denoiser.prepare_frame(
        FrameSequence(1),
        thresholds(noise_model()),
        SpatialCountBinding::LegacyHalfFloatBuffer(&legacy_buf),
    );
    assert_eq!(
        denoiser.refusal_for(&frame),
        Err(SpatialRefusal::LegacyCountAdapterDisabled)
    );

    let in_place = MosaicStageFrame {
        planes: MosaicStagePlanes::InPlace { mosaic: &plane_in },
        ..frame
    };
    denoiser.prepare_frame(
        FrameSequence(1),
        thresholds(noise_model()),
        SpatialCountBinding::SingleFrame,
    );
    assert_eq!(denoiser.refusal_for(&in_place), Err(SpatialRefusal::WrongPlaneLayout));

    support::assert_no_validation_errors(&context);
}

#[test]
fn bilateral_gpu_matches_cpu_across_all_layouts_counts_knobs_and_bypasses() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let cw = WIDTH / 2;
    let ch = HEIGHT / 2;
    let shading = Shading::Map(support::lens_map::steep_map());

    let plane_in = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let scratch = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let plane_out = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();

    // 1. Проверка по всем 4 раскладкам CFA: SingleFrame, luma-only, chroma-only и пропуски.
    let mut denoiser = SpatialDenoiser::new(&context, bilateral_config(extent, false)).unwrap();
    assert_eq!(denoiser.memory_bytes().intermediate_images, 0);

    let th = thresholds(noise_model());
    let mut seq = 1_u64;

    for (pattern, layout) in LAYOUTS {
        let meaning = DetachedMeaning::with_shading(&context, pattern, extent, &shading);
        let geom = PlaneGeometry::new(PixelSize::new(WIDTH, HEIGHT), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
        let (gains, clip) = build_gains_and_clips(&meaning, geom);
        let values = build_test_frame(geom, &clip, 0x1100 + u64::from(layout as u8));
        let cpu_mosaic = MosaicPlane::new(geom, values.clone()).unwrap();
        let cpu_input = FrameInput {
            mosaic: &cpu_mosaic,
            gains: &gains,
            clip: &clip,
        };

        for (tag, params) in [
            ("default", SpatialParams::default()),
            (
                "luma_zero",
                SpatialParams {
                    luma_strength: LumaStrength::new(0.0).unwrap(),
                    chroma_strength: ChromaStrength::new(3.5).unwrap(),
                    detail_preserve: DetailPreserve::new(1.5).unwrap(),
                    shadow_boost: ShadowBoost::new(2.0).unwrap(),
                    shadow_level: SpatialShadowLevel::new(0.05).unwrap(),
                    fresh_boost: FreshBoost::new(2.0).unwrap(),
                },
            ),
            (
                "chroma_zero",
                SpatialParams {
                    luma_strength: LumaStrength::new(2.0).unwrap(),
                    chroma_strength: ChromaStrength::new(0.0).unwrap(),
                    detail_preserve: DetailPreserve::new(0.75).unwrap(),
                    shadow_boost: ShadowBoost::new(1.8).unwrap(),
                    shadow_level: SpatialShadowLevel::new(0.04).unwrap(),
                    fresh_boost: FreshBoost::new(1.6).unwrap(),
                },
            ),
        ] {
            denoiser.set_params(params);
            let slot = (seq as usize) & 1;
            let (cpu_out, cpu_outcome) = run_spatial_frame(
                SpatialVariant::Bilateral,
                &cpu_input,
                &th,
                SpatialCountInput::SingleFrame,
                &params,
            )
            .unwrap();
            assert_eq!(
                cpu_outcome,
                SpatialOutcome::Applied {
                    count_source: SpatialCountKind::SingleFrame
                }
            );

            let gpu_out = run_gpu_bilateral(
                &context,
                &mut denoiser,
                &meaning,
                &plane_in,
                &scratch,
                &plane_out,
                extent,
                pattern,
                slot,
                seq,
                &values,
                th,
                SpatialCountBinding::SingleFrame,
            );
            assert_eq!(
                *denoiser.last_outcome(),
                SpatialGpuOutcome::Processed(SpatialOutcome::Applied {
                    count_source: SpatialCountKind::SingleFrame
                })
            );
            assert_gpu_matches_cpu(&format!("{layout:?}/{tag}"), &gpu_out, &cpu_out, &values, &clip);
            seq += 1;
        }
    }

    // 2. Пропуски бит-в-бит: NoNoiseModel, NoCountMap, ZeroStrength.
    let meaning = DetachedMeaning::with_shading(&context, BayerPattern::BGGR, extent, &shading);
    let geom = PlaneGeometry::new(
        PixelSize::new(WIDTH, HEIGHT),
        PlaneOrigin { left: 0, top: 0 },
        BayerLayout::Bggr,
    )
    .unwrap();
    let (_, clip) = build_gains_and_clips(&meaning, geom);
    let values = build_test_frame(geom, &clip, 0x2200);
    let expected_bits: Vec<u32> = values.iter().map(|v| v.to_bits()).collect();

    let unavail = NoiseThresholds::from_outcome(noise_model::NoiseModelOutcome::Unavailable(
        NoModelReason::ProfileAbsent,
    ));
    for (label, noise_arg, counts_arg, params, expected_reason) in [
        (
            "no_noise",
            unavail,
            SpatialCountBinding::SingleFrame,
            SpatialParams::default(),
            SpatialBypassReason::NoNoiseModel(NoModelReason::ProfileAbsent),
        ),
        (
            "no_count",
            th,
            SpatialCountBinding::Missing,
            SpatialParams::default(),
            SpatialBypassReason::NoCountMap,
        ),
        (
            "zero_strength",
            th,
            SpatialCountBinding::SingleFrame,
            SpatialParams {
                luma_strength: LumaStrength::new(0.0).unwrap(),
                chroma_strength: ChromaStrength::new(0.0).unwrap(),
                ..SpatialParams::default()
            },
            SpatialBypassReason::ZeroStrength,
        ),
    ] {
        denoiser.set_params(params);
        let slot = (seq as usize) & 1;
        let gpu_bypass = run_gpu_bilateral(
            &context,
            &mut denoiser,
            &meaning,
            &plane_in,
            &scratch,
            &plane_out,
            extent,
            BayerPattern::BGGR,
            slot,
            seq,
            &values,
            noise_arg,
            counts_arg,
        );
        assert_eq!(
            *denoiser.last_outcome(),
            SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(expected_reason)),
            "{label}"
        );
        assert_eq!(
            gpu_bypass.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            expected_bits,
            "{label}: bypass должен копировать бит-в-бит"
        );
        seq += 1;
    }

    // 3. Проверка с реальной `ByteStorageImage` от `TemporalDenoiser` (`MemoryForm::Anchored`):
    //    несколько кадров с движением в правом прямоугольнике → разный счёт `N` по кадру.
    let mut temporal = TemporalDenoiser::new(
        &context,
        &TemporalDenoiserConfig {
            extent,
            frame_slots: 2,
            precision: denoise_vulkan::HistoryPrecision::F16,
            memory_form: MemoryForm::Anchored,
            variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
            params: temporal_params(32.0, HistorySampler::CatmullRom),
        },
    )
    .unwrap();
    let (gains, _) = build_gains_and_clips(&meaning, geom);
    let temporal_buf = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    for frame_idx in 0_u64..4 {
        let mut frame_vals = build_test_frame(geom, &clip, 0x3300);
        if frame_idx > 0 {
            // Движущийся блок справа получает сброс к N = 1, фон копится до N > 1.
            for y in 4..20 {
                for x in 32..48 {
                    frame_vals[idx(x, y)] += 0.25 * (frame_idx as f32);
                }
            }
        }
        temporal_buf.upload_blocking(&floats_to_bytes(&frame_vals)).unwrap();
        let facts = TemporalFrameFacts {
            stream: stream(),
            sequence: FrameSequence(frame_idx),
            noise: th,
            alignment: if frame_idx == 0 {
                FrameAlignment::AssumedStatic
            } else {
                shift(0.0, 0.0)
            },
            alignment_reference: denoise_vulkan::AlignmentReference::PreviousFrame,
            exposure: exposure(400),
        };
        temporal.prepare_frame(&facts);
        let t_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::InPlace { mosaic: &temporal_buf },
            meaning: &meaning.meaning,
            extent,
            pattern: BayerPattern::BGGR,
            frame_slot: (frame_idx as usize) & 1,
            stream: StreamGeneration(1),
            sequence: frame_idx,
        };
        temporal.check(&t_frame).unwrap();
        run_one_shot_blocking(&context, |cmd| {
            temporal.record(cmd, &t_frame).unwrap();
            Ok(())
        })
        .unwrap();
        temporal.release_slot_after_fence((frame_idx as usize) & 1).unwrap();
    }
    let count_image = temporal.latest_frame_counts().expect("карта накопления Anchored");
    let count_bytes = count_image
        .read_bytes_blocking(StorageImagePreviousUse::SampledRead(ConsumerStage::Compute))
        .unwrap();
    assert!(
        count_bytes.iter().any(|&b| ByteCount::decode(b).frames > 1.5)
            && count_bytes.iter().any(|&b| ByteCount::decode(b).frames <= 1.0),
        "в карте должны быть и накопленные, и свежие ячейки"
    );

    denoiser.set_params(SpatialParams::default());
    let slot = (seq as usize) & 1;
    let cpu_mosaic = MosaicPlane::new(geom, values.clone()).unwrap();
    let (cpu_cell_out, _) = run_spatial_frame(
        SpatialVariant::Bilateral,
        &FrameInput {
            mosaic: &cpu_mosaic,
            gains: &gains,
            clip: &clip,
        },
        &th,
        SpatialCountInput::CellByteCounts {
            counts: &count_bytes,
            cell_width: cw,
            cell_height: ch,
        },
        &SpatialParams::default(),
    )
    .unwrap();
    let gpu_cell_out = run_gpu_bilateral(
        &context,
        &mut denoiser,
        &meaning,
        &plane_in,
        &scratch,
        &plane_out,
        extent,
        BayerPattern::BGGR,
        slot,
        seq,
        &values,
        th,
        SpatialCountBinding::CellByteImage(count_image),
    );
    assert_eq!(
        *denoiser.last_outcome(),
        SpatialGpuOutcome::Processed(SpatialOutcome::Applied {
            count_source: SpatialCountKind::AccumulationMap
        })
    );
    assert_gpu_matches_cpu("anchored_cell_byte_image", &gpu_cell_out, &cpu_cell_out, &values, &clip);
    seq += 1;

    // 4. Полный диапазон N = 0, 1..=32 (через адаптер в ту же `ByteStorageImage` R8_UINT).
    let mut legacy_denoiser = SpatialDenoiser::new(&context, bilateral_config(extent, true)).unwrap();
    assert_eq!(legacy_denoiser.memory_bytes().intermediate_images, 0);
    assert_eq!(legacy_denoiser.memory_bytes().count_adapter_image, u64::from(cw * ch));

    let mut hf_words = Vec::with_capacity(WIDTH as usize * HEIGHT as usize / 2);
    let mut expected_cell_bytes = vec![0_u8; (cw * ch) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let cell_idx = (cy * cw + cx) as usize;
            let n = if cell_idx.is_multiple_of(33) {
                0.0_f32
            } else {
                (cell_idx % 32 + 1) as f32
            };
            expected_cell_bytes[cell_idx] = if n == 0.0 {
                0
            } else {
                ByteCount::encode(n, denoise_model::SensorSaturation::Unsaturated)
            };
        }
    }
    for _y in 0..HEIGHT {
        let cy = _y / 2;
        for cx in 0..(WIDTH / 2) {
            let cell_idx = (cy * cw + cx) as usize;
            let n = if cell_idx.is_multiple_of(33) {
                0.0_f32
            } else {
                ((cy * cw + cx) as usize % 32 + 1) as f32
            };
            let h = u32::from(f32_to_f16_bits(n));
            hf_words.push(h | (h << 16));
        }
    }
    let hf_bytes: Vec<u8> = hf_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let hf_buf = DeviceBuffer::new(&context, hf_bytes.len() as u64).unwrap();
    hf_buf.upload_blocking(&hf_bytes).unwrap();

    let (cpu_var_out, _) = run_spatial_frame(
        SpatialVariant::Bilateral,
        &FrameInput {
            mosaic: &cpu_mosaic,
            gains: &gains,
            clip: &clip,
        },
        &th,
        SpatialCountInput::CellByteCounts {
            counts: &expected_cell_bytes,
            cell_width: cw,
            cell_height: ch,
        },
        &SpatialParams::default(),
    )
    .unwrap();
    let gpu_var_out = run_gpu_bilateral(
        &context,
        &mut legacy_denoiser,
        &meaning,
        &plane_in,
        &scratch,
        &plane_out,
        extent,
        BayerPattern::BGGR,
        (seq as usize) & 1,
        seq,
        &values,
        th,
        SpatialCountBinding::LegacyHalfFloatBuffer(&hf_buf),
    );
    assert_gpu_matches_cpu("varying_counts_0_to_32", &gpu_var_out, &cpu_var_out, &values, &clip);

    support::assert_no_validation_errors(&context);
}
