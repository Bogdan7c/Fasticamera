//! Паритет GPU ↔ CPU, учёт памяти, жизненный цикл и отказы для кандидата 2 пространственного слоя (`LumaChroma`).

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
    ChromaStrength, LumaStrength, SpatialBypassReason, SpatialCountInput, SpatialCountKind, SpatialOutcome,
    SpatialParams, SpatialVariant, run_spatial_frame,
};
use denoise_model::{
    ClipPlane, FrameInput, GainPlane, HistorySampler, MemoryForm, MosaicPlane, NoiseCheckParams, NoiseThresholds,
    PlaneGeometry, PlaneOrigin, SensorSaturation, TemporalVariant,
};
use denoise_vulkan::layout::f16_bits_to_f32;
use denoise_vulkan::spatial::common_uniforms::SPATIAL_FRAME_UNIFORM_BYTES;
use denoise_vulkan::{
    AlignmentReference, HistoryPrecision, SpatialCountBinding, SpatialCreateError, SpatialDenoiser,
    SpatialDenoiserConfig, SpatialGpuOutcome, SpatialRefusal, TemporalDenoiser, TemporalDenoiserConfig,
    TemporalFrameFacts,
};
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::live_objects::LiveObjectKind;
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

fn build_gains_and_clip(meaning: &DetachedMeaning, geom: PlaneGeometry) -> (GainPlane, ClipPlane) {
    let mf = meaning.meaning.facts();
    let w = geom.width();
    let h = geom.height();
    let mut gain_vals = Vec::with_capacity(geom.sample_count());
    let mut clip_vals = Vec::with_capacity(geom.sample_count());
    for y in 0..h {
        for x in 0..w {
            gain_vals.push(mf.sample_gain(x, y));
            clip_vals.push(mf.clip_level(x, y));
        }
    }
    (
        GainPlane::new(geom, &gain_vals).unwrap(),
        ClipPlane::new(geom, &clip_vals).unwrap(),
    )
}

fn make_test_scene(geom: PlaneGeometry, clip: &ClipPlane, seed: u64, clipped_coords: &[(u32, u32)]) -> Vec<f32> {
    let w = geom.width();
    let h = geom.height();
    let mut rng = Noise::new(seed);
    let mut values = Vec::with_capacity(geom.sample_count());
    for y in 0..h {
        for x in 0..w {
            // Градиент + цветной узор + тёмный участок около нуля с отрицательным шумом + резкий край.
            let nx = x as f32 / w as f32;
            let ny = y as f32 / h as f32;
            let in_dark = x < w / 3 && y < h / 3;
            let in_step = x > (2 * w) / 3 && y > h / 2;
            let base = if in_dark {
                0.0005
            } else if in_step {
                0.35 + if (x + y) % 2 == 0 { 0.04 } else { -0.02 }
            } else {
                0.06 + 0.14 * nx + 0.08 * ny + 0.03 * (nx * 9.0).sin()
            };
            let sigma = if in_dark { 0.006 } else { 0.015 };
            values.push(base + sigma * rng.gaussian() as f32);
        }
    }
    for &(cx, cy) in clipped_coords {
        let i = (cy * w + cx) as usize;
        values[i] = clip.level(cx, cy).level() + 0.05;
    }
    values
}

/// Упаковать целочисленное число кадров `0..=64` в `f16` (без насыщения) для проверки через адаптер.
fn encode_integer_f16(n: u32) -> u16 {
    if n == 0 {
        return 0;
    }
    let f = n as f32;
    let bits = f.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    let mant = (bits >> 13) & 0x3ff;
    let encoded = (((exp + 15) as u16) << 10) | (mant as u16);
    assert_eq!(f16_bits_to_f32(encoded), f);
    encoded
}

fn run_gpu_spatial(
    context: &GpuContext,
    denoiser: &mut SpatialDenoiser,
    plane_in: &DeviceBuffer,
    scratch: &DeviceBuffer,
    plane_out: &DeviceBuffer,
    meaning: &DetachedMeaning,
    extent: vk::Extent2D,
    pattern: BayerPattern,
    frame_slot: usize,
    sequence: u64,
) -> Vec<f32> {
    let frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: plane_in,
            scratch,
            output: plane_out,
        }),
        meaning: &meaning.meaning,
        extent,
        pattern,
        frame_slot,
        stream: StreamGeneration(1),
        sequence,
    };
    denoiser.check(&frame).unwrap();
    run_one_shot_blocking(context, |cmd| {
        denoiser.record(cmd, &frame).unwrap();
        Ok(())
    })
    .unwrap();
    denoiser.release_slot_after_fence(frame_slot).unwrap();
    bytes_to_floats(&plane_out.read_back_blocking().unwrap())
}

fn assert_parity(
    label: &str,
    gpu: &[f32],
    cpu: &[f32],
    input: &[f32],
    width: u32,
    clipped_coords: &[(u32, u32)],
    tol: f32,
) {
    assert_eq!(gpu.len(), cpu.len());
    let mut max_diff = 0.0_f32;
    let mut max_idx = 0_usize;
    for (i, (&g, &c)) in gpu.iter().zip(cpu.iter()).enumerate() {
        assert!(g.is_finite(), "{label}: GPU NaN/Inf at {i}: {g}");
        assert!(c.is_finite(), "{label}: CPU NaN/Inf at {i}: {c}");
        let diff = (g - c).abs();
        if diff > max_diff {
            max_diff = diff;
            max_idx = i;
        }
        assert!(
            diff <= tol,
            "{label} idx {i} ({}, {}): gpu={g} cpu={c} diff={diff} > {tol}",
            i as u32 % width,
            i as u32 / width
        );
    }
    for &(cx, cy) in clipped_coords {
        let i = (cy * width + cx) as usize;
        assert_eq!(
            gpu[i].to_bits(),
            input[i].to_bits(),
            "{label}: пересвеченный ({cx}, {cy}) не сохранён бит-в-бит на GPU"
        );
        assert_eq!(
            cpu[i].to_bits(),
            input[i].to_bits(),
            "{label}: пересвеченный ({cx}, {cy}) не сохранён бит-в-бит на CPU"
        );
    }
    let _ = (max_diff, max_idx);
}

fn lc_config(extent: vk::Extent2D, frame_slots: usize, allow_legacy: bool) -> SpatialDenoiserConfig {
    SpatialDenoiserConfig {
        extent,
        frame_slots,
        variant: SpatialVariant::LumaChroma,
        params: SpatialParams::default(),
        allow_legacy_half_float_counts: allow_legacy,
    }
}

fn assert_bit_exact(actual: &[f32], expected: &[f32]) {
    assert_eq!(
        actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );
}

#[test]
fn luma_chroma_lifecycle_memory_refusals_and_bypasses() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };

    let before_err = context.live_objects();
    assert!(matches!(
        SpatialDenoiser::new(&context, lc_config(vk::Extent2D { width: 65, height: 48 }, 2, false)),
        Err(SpatialCreateError::Extent(_))
    ));
    assert!(matches!(
        SpatialDenoiser::new(&context, lc_config(vk::Extent2D { width: 64, height: 48 }, 0, false)),
        Err(SpatialCreateError::NoFrameSlots)
    ));
    assert_eq!(context.live_objects(), before_err);

    // Проверка точного объёма 2 * qw * qh * 8 для кратного 4 (64×48) и некратного 4 (66×50).
    for (w, h, expected_qw, expected_qh) in [(64_u32, 48_u32, 16_u64, 12_u64), (66_u32, 50_u32, 17_u64, 13_u64)] {
        let extent = vk::Extent2D { width: w, height: h };
        let before = context.live_objects();
        let denoiser = SpatialDenoiser::new(&context, lc_config(extent, 2, false)).unwrap();
        let after = context.live_objects();
        assert_eq!(
            after.count(LiveObjectKind::Pipeline) - before.count(LiveObjectKind::Pipeline),
            5
        );
        assert_eq!(denoiser.access(), MosaicStageAccess::ReadNeighbours);
        assert_eq!(*denoiser.last_outcome(), SpatialGpuOutcome::NoFrameYet);

        let mem = denoiser.memory_bytes();
        assert_eq!(mem.intermediate_images, 2 * expected_qw * expected_qh * 8);
        assert_eq!(mem.count_adapter_image, 0);
        assert_eq!(mem.frame_uniforms, 2 * SPATIAL_FRAME_UNIFORM_BYTES);
    }

    // Проверка отказов и байпасов.
    let extent = vk::Extent2D { width: 64, height: 48 };
    let mut denoiser = SpatialDenoiser::new(&context, lc_config(extent, 2, false)).unwrap();
    let meaning = DetachedMeaning::new(&context, BayerPattern::RGGB, extent);
    let bytes_len = u64::from(extent.width * extent.height * 4);
    let plane_in = DeviceBuffer::new(&context, bytes_len).unwrap();
    let scratch = DeviceBuffer::new(&context, bytes_len).unwrap();
    let plane_out = DeviceBuffer::new(&context, bytes_len).unwrap();

    let stage_frame = MosaicStageFrame {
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
    assert_eq!(denoiser.refusal_for(&stage_frame), Err(SpatialRefusal::FactsMissing));

    let wrong_count_img = ByteStorageImage::new(&context, vk::Extent2D { width: 16, height: 12 }).unwrap();
    denoiser.prepare_frame(
        FrameSequence(2),
        thresholds(noise_model()),
        SpatialCountBinding::CellByteImage(&wrong_count_img),
    );
    assert_eq!(
        denoiser.refusal_for(&stage_frame),
        Err(SpatialRefusal::FactsForAnotherFrame { prepared: 2, frame: 1 })
    );

    denoiser.prepare_frame(
        FrameSequence(1),
        thresholds(noise_model()),
        SpatialCountBinding::CellByteImage(&wrong_count_img),
    );
    assert_eq!(
        denoiser.refusal_for(&stage_frame),
        Err(SpatialRefusal::CountImageExtentMismatch {
            expected: (32, 24),
            actual: (16, 12)
        })
    );

    let shared_frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: &plane_in,
            scratch: &scratch,
            output: &plane_in,
        }),
        ..stage_frame
    };
    denoiser.prepare_frame(
        FrameSequence(1),
        thresholds(noise_model()),
        SpatialCountBinding::SingleFrame,
    );
    assert_eq!(
        denoiser.refusal_for(&shared_frame),
        Err(SpatialRefusal::NeighbourPlanesShared)
    );

    // Байпасы: NoNoiseModel, NoCountMap, ZeroStrength → выход = вход бит-в-бит.
    let input_vals: Vec<f32> = (0..(extent.width * extent.height))
        .map(|i| -0.01 + 0.0003 * (i as f32))
        .collect();
    plane_in.upload_blocking(&floats_to_bytes(&input_vals)).unwrap();

    let unavail = NoiseThresholds::from_outcome(noise_model::NoiseModelOutcome::Unavailable(
        NoModelReason::ProfileAbsent,
    ));
    denoiser.prepare_frame(FrameSequence(1), unavail, SpatialCountBinding::SingleFrame);
    let out_no_noise = run_gpu_spatial(
        &context,
        &mut denoiser,
        &plane_in,
        &scratch,
        &plane_out,
        &meaning,
        extent,
        BayerPattern::RGGB,
        0,
        1,
    );
    assert_eq!(
        *denoiser.last_outcome(),
        SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(SpatialBypassReason::NoNoiseModel(
            NoModelReason::ProfileAbsent
        )))
    );
    assert_bit_exact(&out_no_noise, &input_vals);

    denoiser.prepare_frame(
        FrameSequence(2),
        thresholds(noise_model()),
        SpatialCountBinding::Missing,
    );
    let out_no_count = run_gpu_spatial(
        &context,
        &mut denoiser,
        &plane_in,
        &scratch,
        &plane_out,
        &meaning,
        extent,
        BayerPattern::RGGB,
        1,
        2,
    );
    assert_eq!(
        *denoiser.last_outcome(),
        SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(SpatialBypassReason::NoCountMap))
    );
    assert_bit_exact(&out_no_count, &input_vals);

    denoiser.set_params(SpatialParams {
        luma_strength: LumaStrength::new(0.0).unwrap(),
        chroma_strength: ChromaStrength::new(0.0).unwrap(),
        ..SpatialParams::default()
    });
    denoiser.prepare_frame(
        FrameSequence(3),
        thresholds(noise_model()),
        SpatialCountBinding::SingleFrame,
    );
    let out_zero = run_gpu_spatial(
        &context,
        &mut denoiser,
        &plane_in,
        &scratch,
        &plane_out,
        &meaning,
        extent,
        BayerPattern::RGGB,
        0,
        3,
    );
    assert_eq!(
        *denoiser.last_outcome(),
        SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(SpatialBypassReason::ZeroStrength))
    );
    assert_bit_exact(&out_zero, &input_vals);

    support::assert_no_validation_errors(&context);
}

#[test]
fn luma_chroma_gpu_matches_cpu_across_layouts_shading_strengths_and_odd_cells() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };

    // 66×50 даёт cw=33, ch=25 (некратные 4 стороны: qw=17, qh=13 — проверяется зажим края).
    let width = 66_u32;
    let height = 50_u32;
    let cw = width / 2;
    let ch = height / 2;
    let extent = vk::Extent2D { width, height };
    let shading = Shading::Map(support::lens_map::steep_map());
    let th = thresholds(noise_model());
    let clipped_coords = [(6_u32, 6_u32), (32_u32, 24_u32), (64_u32, 48_u32)];

    let bytes_len = u64::from(width * height * 4);
    let plane_in = DeviceBuffer::new(&context, bytes_len).unwrap();
    let scratch = DeviceBuffer::new(&context, bytes_len).unwrap();
    let plane_out = DeviceBuffer::new(&context, bytes_len).unwrap();

    // Подготовка буфера карты накопления с N = 0 и N = 1..=32 (через адаптер в ByteStorageImage).
    let hf_count_buf = DeviceBuffer::new(&context, u64::from(width * height * 2)).unwrap();
    let mut cell_bytes_cpu = Vec::with_capacity((cw * ch) as usize);
    let mut hf_words = vec![0_u32; ((width * height) / 2) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let idx_cell = cy * cw + cx;
            // Покрываем 0 (свежая без памяти) и диапазон 1..=32.
            let n = if idx_cell.is_multiple_of(33) {
                0
            } else {
                (idx_cell % 32) + 1
            };
            let encoded_byte = if n == 0 {
                0
            } else {
                ByteCount::encode(n as f32, SensorSaturation::Unsaturated)
            };
            cell_bytes_cpu.push(encoded_byte);

            let half = u32::from(encode_integer_f16(n));
            let pair = half | (half << 16);
            let y0 = cy * 2;
            let x0 = cx * 2;
            hf_words[((y0 * width + x0) / 2) as usize] = pair;
            hf_words[(((y0 + 1) * width + x0) / 2) as usize] = pair;
        }
    }
    let hf_raw_bytes: Vec<u8> = hf_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    hf_count_buf.upload_blocking(&hf_raw_bytes).unwrap();

    let mut denoiser = SpatialDenoiser::new(
        &context,
        SpatialDenoiserConfig {
            extent,
            frame_slots: 2,
            variant: SpatialVariant::LumaChroma,
            params: SpatialParams::default(),
            allow_legacy_half_float_counts: true,
        },
    )
    .unwrap();
    assert_eq!(denoiser.memory_bytes().intermediate_images, 2 * 17 * 13 * 8);

    let cases: [(&str, SpatialParams, bool); 4] = [
        ("default_single", SpatialParams::default(), false),
        (
            "chroma_only",
            SpatialParams {
                luma_strength: LumaStrength::new(0.0).unwrap(),
                ..SpatialParams::default()
            },
            false,
        ),
        (
            "luma_only",
            SpatialParams {
                chroma_strength: ChromaStrength::new(0.0).unwrap(),
                ..SpatialParams::default()
            },
            false,
        ),
        ("varying_counts_0_to_32", SpatialParams::default(), true),
    ];

    let mut seq = 1_u64;
    for (pattern, layout) in LAYOUTS {
        let meaning = DetachedMeaning::with_shading(&context, pattern, extent, &shading);
        let geom = PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
        let (gains, clip) = build_gains_and_clip(&meaning, geom);
        let values = make_test_scene(geom, &clip, 0x9001 + u64::from(layout as u8), &clipped_coords);
        let mosaic = MosaicPlane::new(geom, values.clone()).unwrap();
        plane_in.upload_blocking(&floats_to_bytes(&values)).unwrap();

        for (case_name, params, use_counts) in cases {
            denoiser.set_params(params);
            plane_out.upload_blocking(&vec![0xff_u8; bytes_len as usize]).unwrap();

            let (cpu_counts, gpu_counts, expected_kind) = if use_counts {
                (
                    SpatialCountInput::CellByteCounts {
                        counts: &cell_bytes_cpu,
                        cell_width: cw,
                        cell_height: ch,
                    },
                    SpatialCountBinding::LegacyHalfFloatBuffer(&hf_count_buf),
                    SpatialCountKind::AccumulationMap,
                )
            } else {
                (
                    SpatialCountInput::SingleFrame,
                    SpatialCountBinding::SingleFrame,
                    SpatialCountKind::SingleFrame,
                )
            };

            let (cpu_out, cpu_outcome) = run_spatial_frame(
                SpatialVariant::LumaChroma,
                &FrameInput {
                    mosaic: &mosaic,
                    gains: &gains,
                    clip: &clip,
                },
                &th,
                cpu_counts,
                &params,
            )
            .unwrap();
            assert_eq!(
                cpu_outcome,
                SpatialOutcome::Applied {
                    count_source: expected_kind
                }
            );

            denoiser.prepare_frame(FrameSequence(seq), th, gpu_counts);
            let slot = (seq % 2) as usize;
            let gpu_out = run_gpu_spatial(
                &context,
                &mut denoiser,
                &plane_in,
                &scratch,
                &plane_out,
                &meaning,
                extent,
                pattern,
                slot,
                seq,
            );
            assert_eq!(
                *denoiser.last_outcome(),
                SpatialGpuOutcome::Processed(SpatialOutcome::Applied {
                    count_source: expected_kind
                })
            );

            assert_parity(
                &format!("{layout:?}/{case_name}"),
                &gpu_out,
                cpu_out.values(),
                &values,
                width,
                &clipped_coords,
                3e-3,
            );
            seq += 1;
        }
    }

    support::assert_no_validation_errors(&context);
}

#[test]
fn luma_chroma_cell_byte_image_from_anchored_temporal_matches_cpu() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };

    let width = 64_u32;
    let height = 48_u32;
    let cw = width / 2;
    let ch = height / 2;
    let extent = vk::Extent2D { width, height };
    let pattern = BayerPattern::BGGR;
    let layout = denoise_model::BayerLayout::Bggr;
    let shading = Shading::Map(support::lens_map::steep_map());
    let meaning = DetachedMeaning::with_shading(&context, pattern, extent, &shading);
    let geom = PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
    let (gains, clip) = build_gains_and_clip(&meaning, geom);
    let model = noise_model();
    let th = thresholds(model);

    let bytes_len = u64::from(width * height * 4);
    let temporal_plane = DeviceBuffer::new(&context, bytes_len).unwrap();
    let temporal_scratch = DeviceBuffer::new(&context, bytes_len).unwrap();
    let spatial_out = DeviceBuffer::new(&context, bytes_len).unwrap();

    let mut temporal = TemporalDenoiser::new(
        &context,
        &TemporalDenoiserConfig {
            extent,
            frame_slots: 2,
            precision: HistoryPrecision::F16,
            memory_form: MemoryForm::Anchored,
            variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
            params: temporal_params(16.0, HistorySampler::CatmullRom),
        },
    )
    .unwrap();

    // Прогоняем 4 кадра опорного временного слоя, чтобы получить реальную `ByteStorageImage`
    // со смешанными N (свежий/насыщенный участок + накопленный фон N=4).
    for frame_idx in 0_u64..4 {
        let mut rng = Noise::new(0xabc0 + frame_idx);
        let mut vals = Vec::with_capacity(geom.sample_count());
        for y in 0..height {
            for x in 0..width {
                let g = f64::from(meaning.meaning.facts().sample_gain(x, y));
                let moving_box =
                    (20 + frame_idx as u32 * 4..30 + frame_idx as u32 * 4).contains(&x) && (16..28).contains(&y);
                let lin = if moving_box { 0.45 } else { 0.08 };
                let truth = lin * g;
                let var = model
                    .variance_after_gain(
                        geom.quad_position(x, y),
                        noise_model::NormalizedSignal::new(truth).unwrap(),
                        noise_model::AppliedGain::new(g).unwrap(),
                    )
                    .value();
                let c = f64::from(meaning.meaning.facts().clip_level(x, y));
                vals.push((truth + var.sqrt() * rng.gaussian()).min(c) as f32);
            }
        }
        vals[0] = clip.level(0, 0).level() + 0.05;
        temporal_plane.upload_blocking(&floats_to_bytes(&vals)).unwrap();

        let facts = TemporalFrameFacts {
            stream: stream(),
            sequence: FrameSequence(frame_idx),
            noise: th,
            alignment: shift(0.0, 0.0),
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure: exposure(400),
        };
        temporal.prepare_frame(&facts);
        let t_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::InPlace {
                mosaic: &temporal_plane,
            },
            meaning: &meaning.meaning,
            extent,
            pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: frame_idx,
        };
        temporal.check(&t_frame).unwrap();
        run_one_shot_blocking(&context, |cmd| {
            temporal.record(cmd, &t_frame).unwrap();
            Ok(())
        })
        .unwrap();
        temporal.release_slot_after_fence(0).unwrap();
    }

    let frame_counts_img = temporal
        .latest_frame_counts()
        .expect("опорная память отдаёт ByteStorageImage счёта кадра");
    let count_bytes = frame_counts_img
        .read_bytes_blocking(StorageImagePreviousUse::SampledRead(ConsumerStage::Compute))
        .unwrap();
    assert_eq!(count_bytes.len(), (cw * ch) as usize);

    // Забираем фактический выход временного слоя как вход пространственного слоя.
    let temporal_out_vals = bytes_to_floats(&temporal_plane.read_back_blocking().unwrap());
    let mut spatial = SpatialDenoiser::new(
        &context,
        SpatialDenoiserConfig {
            extent,
            frame_slots: 2,
            variant: SpatialVariant::LumaChroma,
            params: SpatialParams::default(),
            allow_legacy_half_float_counts: false,
        },
    )
    .unwrap();
    assert_eq!(spatial.memory_bytes().count_adapter_image, 0);

    let mosaic = MosaicPlane::new(geom, temporal_out_vals.clone()).unwrap();
    let (cpu_out, cpu_outcome) = run_spatial_frame(
        SpatialVariant::LumaChroma,
        &FrameInput {
            mosaic: &mosaic,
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
    assert_eq!(
        cpu_outcome,
        SpatialOutcome::Applied {
            count_source: SpatialCountKind::AccumulationMap
        }
    );

    spatial.prepare_frame(
        FrameSequence(10),
        th,
        SpatialCountBinding::CellByteImage(frame_counts_img),
    );
    let gpu_out = run_gpu_spatial(
        &context,
        &mut spatial,
        &temporal_plane,
        &temporal_scratch,
        &spatial_out,
        &meaning,
        extent,
        pattern,
        0,
        10,
    );
    assert_eq!(
        *spatial.last_outcome(),
        SpatialGpuOutcome::Processed(SpatialOutcome::Applied {
            count_source: SpatialCountKind::AccumulationMap
        })
    );

    assert_parity(
        "anchored_cell_byte_image",
        &gpu_out,
        cpu_out.values(),
        &temporal_out_vals,
        width,
        &[(0, 0)],
        3e-3,
    );
    support::assert_no_validation_errors(&context);
}
