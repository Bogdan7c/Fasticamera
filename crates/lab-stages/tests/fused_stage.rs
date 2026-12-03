//! Интеграционные тесты слитой стадии `fused_denoise` в `StageChain`:
//! * регистрация в `StageRegistry::builtin()`, валидация ручек и режим `InPlace`;
//! * прогон нескольких кадров через `NormalizedPlaneFrontPass` -> уменьшение шума и карта накопления `ByteImage`;
//! * живое переключение `spatial_mode` (`bilateral` -> `chroma_half` -> `off`) без сброса памяти.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use std::time::Duration;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use camera_motion::{StreamEpoch, StreamKey};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::saturation::HostRawFrame;
use isp_model::params::IspParams;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageSlot, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig, StreamGeneration,
};
use isp_vulkan::saturation::{
    Raw10Frame, SensorNoiseLevels, SequenceConfig, SequenceExposure, SequenceNoise, SequenceScene, synthesize_sequence,
};
use lab_stages::stages::fused_denoise::{self, SPATIAL_MODE};
use lab_stages::stages::temporal::common_knobs::ALIGNMENT;
use lab_stages::{
    PassportExposure, PlaneOrigin, SettingsSet, StageActivity, StageChain, StageCountStorage, StageFrameFacts,
    StageFrameOutcome, StageGpuSetup, StageMemoryState, StageMotion, StageNoise, StageRegistry,
};
use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};
use support::{assert_no_validation_errors, gpu_context_or_skip, params};

const WIDTH: u32 = 96;
const HEIGHT: u32 = 64;

fn extent() -> vk::Extent2D {
    vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    }
}

fn ready_noise() -> NoiseModelOutcome {
    let facts = SensorNoiseLevels::DEFAULT.in_normalized_units();
    let ch = ChannelNoise {
        shot: f64::from(facts.shot_variance_per_unit),
        read: f64::from(facts.read_variance),
    };
    NoiseModelOutcome::Ready {
        model: NoiseModel::from_channels([ch; 4]).unwrap(),
        provenance: NoiseModelProvenance::PhoneProfile,
    }
}

fn run_frame(
    context: &GpuContext,
    front: &mut NormalizedPlaneFrontPass,
    chain: &mut StageChain,
    isp: &IspParams,
    stream: &StreamKey,
    raw: &Raw10Frame,
    sequence: u64,
    with_stage: bool,
) -> Vec<f32> {
    if with_stage {
        let facts = StageFrameFacts {
            stream,
            sequence: FrameSequence(sequence),
            exposure: PassportExposure {
                exposure_time: Some(Duration::from_millis(10)),
                iso: Some(800),
            },
            noise: StageNoise::Resolved(ready_noise()),
            motion: StageMotion::NOT_REQUESTED,
            plane_origin: PlaneOrigin { left: 0, top: 0 },
        };
        chain.prepare_frame(&facts);
    }
    let host = HostRawFrame::new(context, raw.width, raw.height, raw.row_stride_bytes, &raw.bytes).unwrap();
    let source = host.source();
    let input = NormalizedPlaneFrontInput {
        source: &source,
        params: isp,
        valid_area: ValidArea {
            left: 0,
            top: 0,
            width: WIDTH,
            height: HEIGHT,
        },
        stream: StreamGeneration(1),
        sequence,
    };
    run_one_shot_blocking(context, |cmd| {
        source.record_acquire_for(context, cmd, ConsumerStage::Compute);
        let slot = if with_stage {
            chain.slot()
        } else {
            MosaicStageSlot::Empty
        };
        front
            .record_with_mosaic_stage(cmd, 0, &input, slot)
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
        source.record_release_for(context, cmd, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    front.release_slot_after_fence(0).unwrap();
    if with_stage {
        chain.release_slot_after_fence(0).unwrap();
    }
    let raw_bytes = front
        .plane_for_next_pass()
        .unwrap()
        .buffer()
        .read_back_blocking()
        .unwrap();
    raw_bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect()
}

fn rmse(a: &[f32], b: &[f32]) -> f64 {
    let mse = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| {
            let d = f64::from(x) - f64::from(y);
            d * d
        })
        .sum::<f64>()
        / a.len() as f64;
    mse.sqrt()
}

#[test]
fn fused_stage_is_registered_with_inplace_access() {
    let registry = StageRegistry::builtin();
    assert!(registry.validate().is_ok());
    let factory = registry
        .factories()
        .iter()
        .find(|f| f.descriptor.id == fused_denoise::STAGE.id)
        .expect("стадия fused_denoise должна быть в реестре");
    assert_eq!(factory.descriptor.access, MosaicStageAccess::InPlace);
}

#[test]
fn fused_stage_runs_in_chain_reduces_noise_and_switches_spatial_mode_without_reset() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut front = NormalizedPlaneFrontPass::new(
        &context,
        extent(),
        &NormalizedPlaneFrontPassConfig {
            frame_slots: 1,
            ..NormalizedPlaneFrontPassConfig::default()
        },
    )
    .unwrap();
    let isp = params();
    let stream = StreamKey {
        camera: CameraId::new("0").unwrap(),
        epoch: StreamEpoch(1),
    };
    let clean = synthesize_sequence(
        &SequenceConfig {
            frames: 2,
            scene: SequenceScene::Natural { seed: 11 },
            path_radius_px: 0.0,
            exposure: SequenceExposure::Constant,
            noise: SequenceNoise::Off,
            noise_seed: 1,
        },
        PixelSize::new(WIDTH, HEIGHT),
        0,
    )
    .unwrap();
    let noisy = synthesize_sequence(
        &SequenceConfig {
            frames: 4,
            scene: SequenceScene::Natural { seed: 11 },
            path_radius_px: 0.0,
            exposure: SequenceExposure::Constant,
            noise: SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT),
            noise_seed: 0x8B_CAFE,
        },
        PixelSize::new(WIDTH, HEIGHT),
        0,
    )
    .unwrap();

    let mut chain = StageChain::new(
        &StageGpuSetup {
            context: &context,
            extent: extent(),
            frame_slots: 1,
        },
        &StageRegistry::builtin(),
    )
    .unwrap();

    let clean_plane = run_frame(&context, &mut front, &mut chain, &isp, &stream, &clean[0], 1, false);
    let raw_plane = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[0], 1, false);
    let rmse_raw = rmse(&raw_plane, &clean_plane);

    let mut set = SettingsSet::defaults(&StageRegistry::builtin());
    set.set_activity(fused_denoise::STAGE.id, StageActivity::Enabled)
        .unwrap();
    set.set_choice(fused_denoise::STAGE.id, ALIGNMENT.id, "tripod").unwrap();
    set.set_choice(fused_denoise::STAGE.id, SPATIAL_MODE.id, "bilateral")
        .unwrap();
    chain.apply(&set);

    // Кадры 1..=2: bilateral (`Restarted` -> `Folded`), затем переключаем на `chroma_half` и `off` без сброса памяти.
    let out1 = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[0], 1, true);
    assert!(matches!(
        &chain.frame_outcomes()[..],
        [(id, StageFrameOutcome::Restarted(_))] if *id == fused_denoise::STAGE.id
    ));
    let out2 = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[1], 2, true);
    assert!(matches!(
        &chain.frame_outcomes()[..],
        [(id, StageFrameOutcome::Folded { skipped_frames: 0 })] if *id == fused_denoise::STAGE.id
    ));
    assert!(rmse(&out1, &clean_plane) < rmse_raw);
    assert!(rmse(&out2, &clean_plane) < rmse(&out1, &clean_plane));

    set.set_choice(fused_denoise::STAGE.id, SPATIAL_MODE.id, "chroma_half")
        .unwrap();
    chain.apply(&set);
    let _out3 = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[2], 3, true);
    assert!(matches!(
        &chain.frame_outcomes()[..],
        [(id, StageFrameOutcome::Folded { skipped_frames: 0 })] if *id == fused_denoise::STAGE.id
    ));

    set.set_choice(fused_denoise::STAGE.id, SPATIAL_MODE.id, "bilateral_3x3")
        .unwrap();
    chain.apply(&set);
    let out3b = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[3], 4, true);
    assert!(rmse(&out3b, &clean_plane) < rmse_raw * 0.7);

    set.set_choice(fused_denoise::STAGE.id, SPATIAL_MODE.id, "chroma_half_3x3")
        .unwrap();
    chain.apply(&set);
    let out3c = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[0], 5, true);
    assert!(rmse(&out3c, &clean_plane) < rmse_raw * 0.7);

    set.set_choice(fused_denoise::STAGE.id, SPATIAL_MODE.id, "off").unwrap();
    chain.apply(&set);
    let out4 = run_frame(&context, &mut front, &mut chain, &isp, &stream, &noisy[1], 6, true);
    assert!(matches!(
        &chain.frame_outcomes()[..],
        [(id, StageFrameOutcome::Folded { skipped_frames: 0 })] if *id == fused_denoise::STAGE.id
    ));
    assert!(rmse(&out4, &clean_plane) < rmse_raw * 0.7);

    // Память держит ровно 6 кадров подряд без сбросов при смене spatial_mode.
    let held = chain
        .memory_states()
        .into_iter()
        .find(|(id, _)| *id == fused_denoise::STAGE.id)
        .unwrap()
        .1;
    assert_eq!(held, StageMemoryState::Holding { frames: 6 });

    let (count_stage, count_map) = chain.count_map().expect("карта накопления должна быть доступна");
    assert_eq!(count_stage, fused_denoise::STAGE.id);
    assert!(matches!(
        count_map.storage,
        StageCountStorage::ByteImage { cell_extent, .. }
            if cell_extent == vk::Extent2D { width: WIDTH / 2, height: HEIGHT / 2 }
    ));

    assert_no_validation_errors(&context);
}
