//! GPU-тесты мягкой перевязки якоря (`SoftRebase`, `extent_and_flags.z == 2`):
//! 1. После накопления 8 статических кадров поворот 5° + смена экспозиции 1.5× с `request_soft_rebase()`
//!    НЕ сбрасывают память в 1.0: статический фон удерживает `n_eff` в [4.0, 5.0], средняя яркость
//!    совпадает с новой экспозицией (нет скачка яркости), а движущийся объект отвергается (`n_eff == 1.0`, без привидения).
//! 2. Следующий кадр `Fold` после перевязки продолжает копить в новой системе координат и новой экспозиции.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use std::f64::consts::PI;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::anchored::{AlignmentReference, ByteCount};
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{FrameAlignment, FusedSpatialMode, NoiseCheckParams, PlaneTransform, TemporalParams};
use denoise_vulkan::{FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, TemporalFrameFacts};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, StreamGeneration};
use support::{exposure, noise_model, thresholds};

/// Текстура в координатах сцены `(sx, sy)` и заданная экспозиция (яркость ~ 0.16..0.38).
fn render_rotated_scene(
    width: u32,
    height: u32,
    angle_deg: f64,
    exposure_mult: f32,
    moving_box_x: Option<u32>,
    seed: u64,
) -> Vec<f32> {
    let rad = angle_deg * (PI / 180.0);
    let (sin_a, cos_a) = rad.sin_cos();
    let cx = f64::from(width) * 0.5;
    let cy = f64::from(height) * 0.5;
    let mut rng = support::Noise::new(seed);
    let mut out = vec![0.0_f32; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            // Движущийся контрастный квадрат [mx..mx+14, 10..24].
            let in_moving = moving_box_x.is_some_and(|mx| x >= mx && x < mx + 14 && (10..24).contains(&y));
            let dx = f64::from(x) - cx;
            let dy = f64::from(y) - cy;
            let sx = cx + cos_a * dx - sin_a * dy;
            let sy = cy + sin_a * dx + cos_a * dy;
            let base = if in_moving {
                0.55 * exposure_mult
            } else {
                let pattern = 0.22
                    + 0.08 * (sx * 0.11).sin() as f32 * (sy * 0.13).cos() as f32
                    + 0.04 * ((sx + sy) * 0.05).cos() as f32;
                (pattern * exposure_mult).clamp(0.02, 0.90)
            };
            let sigma = (0.0015_f64 * f64::from(base) + 6.0e-5).sqrt();
            out[(y * width + x) as usize] = (base + (sigma * rng.gaussian()) as f32).clamp(0.0, 0.95);
        }
    }
    out
}

#[test]
fn soft_rebase_preserves_accumulation_normalizes_exposure_and_rejects_moving_object() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let (width, height) = (128_u32, 96_u32);
    let cw = width / 2;
    let extent = vk::Extent2D { width, height };
    let pattern = BayerPattern::RGGB;

    let model = noise_model();
    let thresh = thresholds(model);
    let meaning = support::DetachedMeaning::new(&context, pattern, extent);
    let mut denoiser = FusedDenoiser::new(
        &context,
        &FusedDenoiserConfig {
            extent,
            frame_slots: 1,
            hot_enabled: false,
            hot_params: HotPixelParams::default(),
            static_defect_map: None,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params: TemporalParams {
                limit: AccumulationLimit::new(16.0).unwrap(),
                sampler: HistorySampler::CatmullRom,
                alignment_tolerance: AlignmentTolerance::new(3.0).unwrap(),
                saturation: SaturationLevel::DEFAULT,
            },
            spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes3x3,
            spatial_params: SpatialParams::default(),
            raw_support: None,
            pipeline_profile: FusedPipelineProfile::All,
        },
    )
    .unwrap();

    let plane = DeviceBuffer::new(&context, u64::from(width) * u64::from(height) * 4).unwrap();
    let run_frame = |denoiser: &mut FusedDenoiser,
                     seq: u64,
                     vals: &[f32],
                     alignment: FrameAlignment,
                     alignment_reference: AlignmentReference,
                     iso: u32|
     -> (Vec<f32>, Vec<f32>) {
        plane.upload_blocking(&support::floats_to_bytes(vals)).unwrap();
        denoiser.prepare_frame(&TemporalFrameFacts {
            stream: support::stream(),
            sequence: FrameSequence(seq),
            noise: thresh,
            alignment,
            alignment_reference,
            exposure: exposure(iso),
        });
        let stage_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::InPlace { mosaic: &plane },
            extent,
            pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: seq,
            meaning: &meaning.meaning,
        };
        run_one_shot_blocking(&context, |cmd| {
            denoiser.check(&stage_frame).unwrap();
            denoiser
                .record(cmd, &stage_frame)
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
        })
        .unwrap();
        denoiser.release_slot_after_fence(0).unwrap();
        let out = support::bytes_to_floats(&plane.read_back_blocking().unwrap());
        let bytes = denoiser
            .latest_frame_counts()
            .unwrap()
            .read_bytes_blocking(StorageImagePreviousUse::SampledRead(ConsumerStage::Compute))
            .unwrap();
        let counts: Vec<f32> = bytes.into_iter().map(|b| ByteCount::decode(b).frames).collect();
        (out, counts)
    };

    // 1. Копим 8 статических кадров (ISO 100, угол 0°).
    let ch = height / 2;
    for seq in 1_u64..=8 {
        let vals = render_rotated_scene(width, height, 0.0, 1.0, None, 1000 + seq);
        let (_, counts) = run_frame(
            &mut denoiser,
            seq,
            &vals,
            FrameAlignment::AssumedStatic,
            AlignmentReference::AnchorFrame,
            100,
        );
        if seq == 8 {
            let center_n = counts[((ch / 2) * cw + (cw / 2)) as usize];
            assert!((center_n - 8.0).abs() < 0.25, "ждали n_eff=8.0, вышло {center_n}");
        }
    }

    // 2. Просим мягкую перевязку якоря и подаём кадр 9: поворот 5°, ISO 150 (exposure_ratio = 1.5),
    //    плюс движущийся яркий квадрат x=[80..94], y=[10..24].
    denoiser.request_soft_rebase();
    let angle = 5.0_f64;
    let rad = angle * (PI / 180.0);
    let (sin_a, cos_a) = rad.sin_cos();
    let cx = f64::from(width) * 0.5;
    let cy = f64::from(height) * 0.5;
    let vals9 = render_rotated_scene(width, height, angle, 1.5, Some(80), 2009);
    let align9 = support::homography([
        [cos_a, -sin_a, cx - cos_a * cx + sin_a * cy],
        [sin_a, cos_a, cy - sin_a * cx - cos_a * cy],
        [0.0, 0.0, 1.0],
    ]);
    let (out9, counts9) = run_frame(&mut denoiser, 9, &vals9, align9, AlignmentReference::AnchorFrame, 150);
    assert!(denoiser.last_was_soft_rebase(), "кадр 9 должен выполнить SoftRebase");
    assert!(matches!(denoiser.last_outcome(), FusedOutcome::Folded { .. }));

    // Статический центр после SoftRebase должен удержать n_eff в [3.8, 5.1] (clamp old_count <= 4 + cur).
    let center_n9 = counts9[((ch / 2) * cw + (cw / 2)) as usize];
    assert!(
        (3.8..=5.1).contains(&center_n9),
        "SoftRebase должен удержать ~4-5 кадров в центре, вышло {center_n9}"
    );
    // Движущийся квадрат должен быть отброшен (n_eff == 1.0, без привидения фона).
    let moving_n9 = counts9[(8 * cw + 43) as usize];
    assert!(
        (moving_n9 - 1.0).abs() < 0.05,
        "движущийся квадрат обязан сброситься до 1.0, вышло {moving_n9}"
    );

    // Средняя яркость центра 24×24 в ISO 150 должна соответствовать входу (нет скачка экспозиции от ISO 100).
    let roi_mean = |buf: &[f32]| -> f64 {
        let mut s = 0.0_f64;
        let mut n = 0usize;
        for y in (height / 2 - 12)..(height / 2 + 12) {
            for x in (width / 2 - 12)..(width / 2 + 12) {
                s += f64::from(buf[(y * width + x) as usize]);
                n += 1;
            }
        }
        s / n as f64
    };
    let mean_in9 = roi_mean(&vals9);
    let mean_out9 = roi_mean(&out9);
    assert!(
        (mean_out9 - mean_in9).abs() / mean_in9 < 0.02,
        "яркость при смене экспозиции 1.5x в SoftRebase не должна прыгать: in={mean_in9:.4}, out={mean_out9:.4}"
    );

    // 3. Кадр 10: неподвижный относительно НОВОГО якоря (кадр 9, угол 5°, ISO 150) — должен сложить в [5.0, 6.1].
    let vals10 = render_rotated_scene(width, height, angle, 1.5, None, 2010);
    let align10 = FrameAlignment::Aligned {
        transform: PlaneTransform::IDENTITY,
        expected_error: camera_motion::PixelDistance(0.05),
    };
    let (out10, counts10) = run_frame(
        &mut denoiser,
        10,
        &vals10,
        align10,
        AlignmentReference::AnchorFrame,
        150,
    );
    assert!(!denoiser.last_was_soft_rebase());
    let center_n10 = counts10[((ch / 2) * cw + (cw / 2)) as usize];
    assert!(
        center_n10 > center_n9 + 0.5 && center_n10 <= 6.1,
        "после SoftRebase кадр 10 должен продолжить накопление: {center_n9} -> {center_n10}"
    );
    let mean_out10 = roi_mean(&out10);
    assert!(
        (mean_out10 - mean_in9).abs() / mean_in9 < 0.02,
        "яркость на следующем Fold должна оставаться на уровне новой экспозиции: {mean_out10:.4} vs {mean_in9:.4}"
    );

    drop(denoiser);
    drop(plane);
    drop(meaning);
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
