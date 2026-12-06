//! GPU-тесты тройки пресетов силы шумодава (`Light / Standard / Strong`, `DN124`) на `FusedDenoiser`:
//! 1. `Standard` (`06-bilateral-default.json`) совпадает с `DenoisePreset::default()` бит-в-бит.
//! 2. `Light < Standard < Strong` дают монотонное снижение шума без сдвига среднего у чёрного.
//! 3. Живое переключение через `apply_preset_params` меняет силу подавления шума без сброса
//!    накопленной памяти `Anchored CR5`, без перекомпиляции пайплайнов и без ошибок VVL.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в GPU-тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use denoise_model::anchored::AlignmentReference;
use denoise_model::preset::DenoisePreset;
use denoise_model::{DenoisePresetBank, DenoiseStrength, FrameAlignment, FusedSpatialMode};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame, TemporalFrameFacts,
};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::live_objects::LiveObjectKind;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use isp_model::cfa::BayerPattern;
use isp_model::demosaic::DemosaicMethod;
use isp_model::params::IspParams;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{FrontPassAwbMode, LargestMosaicConfig, OutputAllocation, ViewfinderGeometry};
use support::preview_raw::read_cell_dn_as_mosaic;
use support::{
    Noise, assert_no_validation_errors, exposure, gpu_context_or_skip, noise_model, shift, stream, thresholds,
};

const REPO_LIGHT_JSON: &str = include_str!("../../../device-profiles/denoise/11-strength-light.json");
const REPO_STANDARD_JSON: &str = include_str!("../../../device-profiles/denoise/06-bilateral-default.json");
const REPO_STRONG_JSON: &str = include_str!("../../../device-profiles/denoise/11-strength-strong.json");

fn load_bank() -> DenoisePresetBank {
    DenoisePresetBank::from_json(REPO_LIGHT_JSON, REPO_STANDARD_JSON, REPO_STRONG_JSON)
        .expect("вшитые пресеты Light/Standard/Strong должны быть валидны")
}

fn preview_params() -> IspParams {
    let mut params = support::isp_params(BayerPattern::BGGR);
    params.demosaic = DemosaicMethod::Preview;
    params
}

fn make_denoiser(
    context: &gpu_vulkan::context::GpuContext,
    width: u32,
    height: u32,
    preset: &DenoisePreset,
    spatial_mode: FusedSpatialMode,
) -> FusedDenoiser {
    let cfg = FusedDenoiserConfig {
        extent: vk::Extent2D { width, height },
        frame_slots: 2,
        hot_enabled: preset.hot_pixels_enabled,
        hot_params: preset.hot_pixels,
        static_defect_map: None,
        temporal_knobs: preset.temporal_knobs,
        temporal_params: preset.temporal_params,
        spatial_mode,
        spatial_params: preset.spatial_params,
        raw_support: Some(FusedRawConfig {
            largest_mosaic: LargestMosaicConfig { width, height },
            ..FusedRawConfig::default()
        }),
        pipeline_profile: FusedPipelineProfile::All,
    };
    FusedDenoiser::new(context, &cfg).unwrap()
}

/// Ровный зашумлённый кадр у чёрного (верхняя половина ~`0.002`) и в нижней тени (~`0.025`).
/// В линейных единицах до усиления: симметричный гауссов шум около `0.002` даёт отрицательные
/// значения ниже чёрного, чтобы ловить возможный сдвиг яркости.
fn noisy_flat_raw16(width: u32, height: u32, params: &IspParams, seed: u64) -> (Vec<u16>, Vec<f32>) {
    let mut rng = Noise::new(seed);
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let mut raw = vec![0_u16; (width * height) as usize];
    let mut norm = vec![0.0_f32; (width * height) as usize];
    for y in 0..height {
        let base_linear = if y < height / 2 { 0.002_f64 } else { 0.025_f64 };
        for x in 0..width {
            let sigma = (0.001_f64 * base_linear + 4.0e-5).sqrt();
            let val = base_linear + sigma * rng.gaussian();
            let idx = (y * width + x) as usize;
            let b = black[((y % 2) * 2 + (x % 2)) as usize];
            let code = (val * f64::from(white - b) + f64::from(b)).round().clamp(0.0, 1023.0) as u16;
            raw[idx] = code;
            norm[idx] = (f32::from(code) - b) / (white - b);
        }
    }
    (raw, norm)
}

fn push_frame(
    context: &gpu_vulkan::context::GpuContext,
    denoiser: &mut FusedDenoiser,
    params: &IspParams,
    geometry: ViewfinderGeometry,
    extent: vk::Extent2D,
    seq: u64,
    raw: &SyntheticRaw16,
) -> Vec<f32> {
    let noise = thresholds(noise_model());
    denoiser.prepare_frame(&TemporalFrameFacts {
        stream: stream(),
        sequence: camera_contract::frame_passport::FrameSequence(seq),
        exposure: exposure(400),
        alignment: if seq == 1 {
            FrameAlignment::AssumedStatic
        } else {
            shift(0.0, 0.0)
        },
        alignment_reference: AlignmentReference::PreviousFrame,
        noise,
    });
    let source = raw.source();
    let raw_frame = FusedRawFrame {
        source: &source,
        params,
        geometry,
        awb_mode: FrontPassAwbMode::Skip,
        frame_slot: (seq as usize) % 2,
        stream: StreamGeneration(1),
        sequence: seq,
    };
    run_one_shot_blocking(context, |cb| {
        source.record_acquire_for(context, cb, ConsumerStage::Compute);
        denoiser
            .record_from_raw_with_alignment(cb, &raw_frame, None)
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?;
        source.record_release_for(context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    assert_no_validation_errors(context);
    let _report = denoiser.collect_raw_slot((seq as usize) % 2).unwrap();
    read_cell_dn_as_mosaic(denoiser.current_cleaned_mosaic(), extent, vk::Offset2D { x: 0, y: 0 })
}

/// Среднее и стандартное отклонение по зелёному каналу `G1` в указанном диапазоне строк.
fn green_stats(vals: &[f32], width: u32, y_range: std::ops::Range<u32>) -> (f64, f64) {
    let mut g1 = Vec::new();
    for y in y_range.step_by(2) {
        for x in (1..(width - 2)).step_by(2) {
            if x < 2 || y < 2 {
                continue;
            }
            g1.push(f64::from(vals[(y * width + x) as usize]));
        }
    }
    let n = g1.len() as f64;
    let mean = g1.iter().sum::<f64>() / n;
    let var = g1.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n;
    (mean, var.sqrt())
}

#[test]
fn independent_strength_runs_match_standard_default_and_drop_noise_monotonically() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (width, height) = (64_u32, 64_u32);
    let extent = vk::Extent2D { width, height };
    let params = preview_params();
    let valid_area = camera_contract::geometry::PixelRect {
        left: 0,
        top: 0,
        size: camera_contract::geometry::PixelSize::new(width, height),
    };
    let geometry = ViewfinderGeometry {
        valid_area,
        crop: valid_area,
        sensor_orientation: camera_contract::geometry::SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };

    let bank = load_bank();
    let raws: Vec<(SyntheticRaw16, Vec<f32>)> = (1..=6_u64)
        .map(|seed| {
            let (samples, norm) = noisy_flat_raw16(width, height, &params, 500 + seed);
            (SyntheticRaw16::new(&context, width, height, &samples).unwrap(), norm)
        })
        .collect();
    let (in_dark_mean, in_dark_std) = green_stats(&raws[5].1, width, 4..28);

    // 1. Standard JSON совпадает с DenoisePreset::default() бит-в-бит.
    let mut default_denoiser = make_denoiser(
        &context,
        width,
        height,
        &DenoisePreset::default(),
        FusedSpatialMode::Bilateral5x5,
    );
    let mut std_5x5 = make_denoiser(
        &context,
        width,
        height,
        bank.preset(DenoiseStrength::Standard),
        FusedSpatialMode::Bilateral5x5,
    );
    let mut out_default = Vec::new();
    let mut out_std_5x5 = Vec::new();
    for (idx, (raw, _)) in raws.iter().enumerate() {
        let seq = (idx + 1) as u64;
        out_default = push_frame(&context, &mut default_denoiser, &params, geometry, extent, seq, raw);
        out_std_5x5 = push_frame(&context, &mut std_5x5, &params, geometry, extent, seq, raw);
    }
    assert_eq!(
        out_std_5x5, out_default,
        "Standard JSON обязан давать побитно тот же результат, что DenoisePreset::default()"
    );

    // 2. Монотонное снижение шума Light -> Standard -> Strong и отсутствие сдвига у чёрного.
    let mut stds = [0.0_f64; 3];
    for (idx, strength) in DenoiseStrength::ALL.into_iter().enumerate() {
        let mut d = make_denoiser(
            &context,
            width,
            height,
            bank.preset(strength),
            FusedSpatialMode::Bilateral3x3,
        );
        let mut last = Vec::new();
        for (f_idx, (raw, _)) in raws.iter().enumerate() {
            last = push_frame(&context, &mut d, &params, geometry, extent, (f_idx + 1) as u64, raw);
        }
        let (dark_mean, dark_std) = green_stats(&last, width, 4..28);
        assert!(
            (dark_mean - in_dark_mean).abs() < 2e-3,
            "{strength:?}: сдвиг у чёрного {dark_mean} vs {in_dark_mean}"
        );
        assert!(
            dark_std < in_dark_std * 0.50,
            "{strength:?}: шум не снизился достаточно: {dark_std} vs {in_dark_std}"
        );
        stds[idx] = dark_std;
    }
    assert!(
        stds[2] < stds[1] && stds[1] < stds[0],
        "ожидалось строгое снижение шума Strong < Standard < Light: {:?}",
        stds
    );
}

#[test]
fn live_apply_preset_params_switches_without_memory_reset_or_pipeline_rebuild() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (width, height) = (64_u32, 64_u32);
    let extent = vk::Extent2D { width, height };
    let params = preview_params();
    let valid_area = camera_contract::geometry::PixelRect {
        left: 0,
        top: 0,
        size: camera_contract::geometry::PixelSize::new(width, height),
    };
    let geometry = ViewfinderGeometry {
        valid_area,
        crop: valid_area,
        sensor_orientation: camera_contract::geometry::SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };

    let bank = load_bank();
    let mut denoiser = make_denoiser(
        &context,
        width,
        height,
        bank.preset(DenoiseStrength::Light),
        FusedSpatialMode::Bilateral3x3,
    );
    let pipelines_before = context.live_objects().count(LiveObjectKind::Pipeline);

    let raws: Vec<SyntheticRaw16> = (1..=18_u64)
        .map(|seed| {
            let (samples, _) = noisy_flat_raw16(width, height, &params, 900 + seed);
            SyntheticRaw16::new(&context, width, height, &samples).unwrap()
        })
        .collect();

    let mut std_by_phase = [0.0_f64; 3];
    for (phase_idx, strength) in DenoiseStrength::ALL.into_iter().enumerate() {
        denoiser.apply_preset_params(bank.preset(strength));
        let mut last = Vec::new();
        for local in 0..6 {
            let seq = (phase_idx * 6 + local + 1) as u64;
            last = push_frame(
                &context,
                &mut denoiser,
                &params,
                geometry,
                extent,
                seq,
                &raws[seq as usize - 1],
            );
        }
        let (_mean, dark_std) = green_stats(&last, width, 4..28);
        std_by_phase[phase_idx] = dark_std;
    }

    let acc = denoiser.accounting();
    assert_eq!(
        acc.total_restarts(),
        1,
        "живое переключение силы не должно сбрасывать память: {acc:?}"
    );
    assert_eq!(acc.folds(), 17, "все 17 последующих кадров должны сложиться: {acc:?}");
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        pipelines_before,
        "переключение силы не должно компилировать новые пайплайны"
    );
    assert!(
        std_by_phase[2] < std_by_phase[1] && std_by_phase[1] < std_by_phase[0],
        "ожидалось усиление подавления шума на живой цепочке Light -> Standard -> Strong: {:?}",
        std_by_phase
    );
}
