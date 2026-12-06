//! Интеграционные тесты стадий горячих пикселей и пространственного слоя в `StageChain`:
//! * регистрация всех 4 новых стадий и их причинная расстановка (`hot_pixels` -> временной -> `spatial_*`);
//! * передача карты накопления от `TemporalLabStage` (`Anchored`) к `SpatialLabStage` внутри `StageChain`;
//! * работа пространственного слоя на одиночном кадре и побитовый пропуск при отсутствии модели шума.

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
    MosaicStage, MosaicStageSlot, NeighbourStagePlanes, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig, StreamGeneration,
};
use isp_vulkan::saturation::{
    Raw10Frame, SensorNoiseLevels, SequenceConfig, SequenceExposure, SequenceNoise, SequenceScene, synthesize_sequence,
};
use lab_stages::stages::hot_pixels;
use lab_stages::stages::spatial::common_knobs::LUMA_STRENGTH;
use lab_stages::stages::spatial::{bilateral, chroma_half};
use lab_stages::stages::temporal::common_knobs::ALIGNMENT;
use lab_stages::stages::temporal::noise_check;
use lab_stages::{
    PassportExposure, PlaneOrigin, SettingsSet, StageActivity, StageChain, StageFrameFacts, StageFrameOutcome,
    StageGpuSetup, StageMotion, StageNoise, StageRegistry,
};
use noise_model::{ChannelNoise, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};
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

fn noisy_sequence(frames: usize, noise: SequenceNoise) -> Vec<Raw10Frame> {
    synthesize_sequence(
        &SequenceConfig {
            frames,
            scene: SequenceScene::Natural { seed: 7 },
            path_radius_px: 0.0,
            exposure: SequenceExposure::Constant,
            noise,
            noise_seed: 0x06_CAFE,
        },
        PixelSize::new(WIDTH, HEIGHT),
        0,
    )
    .unwrap()
}

fn run_chain_frame(
    context: &GpuContext,
    front: &mut NormalizedPlaneFrontPass,
    chain: &mut StageChain,
    isp: &IspParams,
    stream: &StreamKey,
    raw: &Raw10Frame,
    sequence: u64,
    noise: Option<NoiseModelOutcome>,
) -> Vec<f32> {
    if let Some(outcome) = noise {
        let facts = StageFrameFacts {
            stream,
            sequence: FrameSequence(sequence),
            exposure: PassportExposure {
                exposure_time: Some(Duration::from_millis(10)),
                iso: Some(800),
            },
            noise: StageNoise::Resolved(outcome),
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
    let with_stage = noise.is_some();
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
fn registry_orders_hot_pixels_before_temporal_and_spatial_after_temporal() {
    let registry = StageRegistry::builtin();
    assert!(registry.validate().is_ok());

    let ids: Vec<&str> = registry.factories().iter().map(|f| f.descriptor.id.0).collect();
    let pos_hot = ids.iter().position(|&id| id == hot_pixels::STAGE.id.0).unwrap();
    let pos_temp = ids.iter().position(|&id| id == noise_check::STAGE.id.0).unwrap();
    let pos_bil = ids.iter().position(|&id| id == bilateral::STAGE.id.0).unwrap();
    let pos_chalf = ids.iter().position(|&id| id == chroma_half::STAGE.id.0).unwrap();

    assert!(pos_hot < pos_temp, "горячие пиксели должны идти до временного слоя");
    assert!(pos_temp < pos_bil && pos_temp < pos_chalf);
}

#[test]
fn spatial_stages_work_both_alone_and_chained_after_anchored_temporal() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let config = NormalizedPlaneFrontPassConfig {
        frame_slots: 1,
        neighbour_stage_planes: NeighbourStagePlanes::Reserved,
        ..NormalizedPlaneFrontPassConfig::default()
    };
    let mut front = NormalizedPlaneFrontPass::new(&context, extent(), &config).unwrap();
    let isp = params();
    let stream = StreamKey {
        camera: CameraId::new("0").unwrap(),
        epoch: StreamEpoch(1),
    };
    let clean_frames = noisy_sequence(2, SequenceNoise::Off);
    let frames = noisy_sequence(3, SequenceNoise::Sensor(SensorNoiseLevels::DEFAULT));
    let mut empty_chain = StageChain::new(
        &StageGpuSetup {
            context: &context,
            extent: extent(),
            frame_slots: 1,
        },
        &StageRegistry::builtin(),
    )
    .unwrap();
    let clean_plane = run_chain_frame(
        &context,
        &mut front,
        &mut empty_chain,
        &isp,
        &stream,
        &clean_frames[0],
        1,
        None,
    );
    let raw_plane = run_chain_frame(
        &context,
        &mut front,
        &mut empty_chain,
        &isp,
        &stream,
        &frames[0],
        1,
        None,
    );
    let rmse_raw = rmse(&raw_plane, &clean_plane);

    for spatial_id in [bilateral::STAGE.id, chroma_half::STAGE.id] {
        // 1. Одиночная пространственная стадия (`SingleFrame`).
        let mut chain = StageChain::new(
            &StageGpuSetup {
                context: &context,
                extent: extent(),
                frame_slots: 1,
            },
            &StageRegistry::builtin(),
        )
        .unwrap();
        let mut set = SettingsSet::defaults(&StageRegistry::builtin());
        set.set_activity(spatial_id, StageActivity::Enabled).unwrap();
        chain.apply(&set);

        let single_out = run_chain_frame(
            &context,
            &mut front,
            &mut chain,
            &isp,
            &stream,
            &frames[0],
            1,
            Some(ready_noise()),
        );
        let outcomes = chain.frame_outcomes();
        assert!(matches!(
            outcomes.as_slice(),
            [(id, StageFrameOutcome::Applied { detail })] if *id == spatial_id && detail.contains("одиночный кадр")
        ));
        if spatial_id == bilateral::STAGE.id {
            assert!(rmse(&single_out, &clean_plane) < rmse_raw * 0.75);
        } else {
            // Для `chroma_half` по Smart Chroma (DN117) проверяем оба режима на `SingleFrame` (`n_eff = 1`):
            // 1) при default `luma_strength = 1.0` падает и цветоразностный (`R`/`B`), и общий яркостный шум;
            // 2) при `luma_strength = 0.0` зелёные G1/G2 (`(x + y) % 2 == 1`) нетронуты бит-в-бит,
            //    а цветоразностный шум (`R`/`B`) заметно падает.
            let rb_rmse = |plane: &[f32]| {
                let mut sum = 0.0_f64;
                let mut n = 0usize;
                for y in 0..HEIGHT as usize {
                    for x in 0..WIDTH as usize {
                        if !(x + y).is_multiple_of(2) {
                            continue;
                        }
                        let idx = y * WIDTH as usize + x;
                        let d = f64::from(plane[idx] - clean_plane[idx]);
                        sum += d * d;
                        n += 1;
                    }
                }
                (sum / n as f64).sqrt()
            };
            assert!(rb_rmse(&single_out) < rb_rmse(&raw_plane) * 0.85);
            assert!(rmse(&single_out, &clean_plane) < rmse_raw * 0.85);

            let mut chroma_only_set = set.clone();
            chroma_only_set.set_knob(spatial_id, LUMA_STRENGTH.id, 0.0).unwrap();
            chain.apply(&chroma_only_set);
            let chroma_only_out = run_chain_frame(
                &context,
                &mut front,
                &mut chain,
                &isp,
                &stream,
                &frames[0],
                2,
                Some(ready_noise()),
            );
            for y in 0..HEIGHT as usize {
                for x in 0..WIDTH as usize {
                    if !(x + y).is_multiple_of(2) {
                        let idx = y * WIDTH as usize + x;
                        assert_eq!(chroma_only_out[idx].to_bits(), raw_plane[idx].to_bits());
                    }
                }
            }
            assert!(rb_rmse(&chroma_only_out) < rb_rmse(&raw_plane) * 0.85);
        }

        // 2. Полная связка: hot_pixels -> temporal_noise_check (Anchored, штатив) -> spatial_*.
        let mut pair_set = SettingsSet::defaults(&StageRegistry::builtin());
        pair_set
            .set_activity(hot_pixels::STAGE.id, StageActivity::Enabled)
            .unwrap();
        pair_set
            .set_activity(noise_check::STAGE.id, StageActivity::Enabled)
            .unwrap();
        pair_set
            .set_choice(noise_check::STAGE.id, ALIGNMENT.id, "tripod")
            .unwrap();
        pair_set.set_activity(spatial_id, StageActivity::Enabled).unwrap();
        chain.apply(&pair_set);

        let mut pair_last = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            pair_last = run_chain_frame(
                &context,
                &mut front,
                &mut chain,
                &isp,
                &stream,
                frame,
                (i + 1) as u64,
                Some(ready_noise()),
            );
        }
        let pair_outcomes = chain.frame_outcomes();
        assert_eq!(pair_outcomes.len(), 3);
        assert!(matches!(pair_outcomes[0], (id, StageFrameOutcome::Applied { .. }) if id == hot_pixels::STAGE.id));
        assert!(matches!(pair_outcomes[1], (id, StageFrameOutcome::Folded { .. }) if id == noise_check::STAGE.id));
        assert!(matches!(
            &pair_outcomes[2],
            (id, StageFrameOutcome::Applied { detail }) if *id == spatial_id && detail.contains("карте накопления")
        ));
        assert!(rmse(&pair_last, &clean_plane) < rmse_raw * 0.65);

        // 3. Отсутствие модели шума -> пропуск бит-в-бит на hot_pixels и spatial.
        let mut solo_hot = SettingsSet::defaults(&StageRegistry::builtin());
        solo_hot.set_activity(spatial_id, StageActivity::Enabled).unwrap();
        chain.apply(&solo_hot);
        let bypass_out = run_chain_frame(
            &context,
            &mut front,
            &mut chain,
            &isp,
            &stream,
            &frames[0],
            10,
            Some(NoiseModelOutcome::Unavailable(NoModelReason::CameraNotInTable)),
        );
        assert_eq!(
            bypass_out.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            raw_plane.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert!(matches!(
            &chain.frame_outcomes()[..],
            [(id, StageFrameOutcome::Bypassed { .. })] if *id == spatial_id
        ));
    }

    assert_no_validation_errors(&context);
}
