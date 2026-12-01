//! Слоты по кругу и несколько кадров в одном сабмите (как у стенда насыщения): итог тот же, что «кадр — сабмит,
//! слот 0». Три слота (нечётное число): каждый слот видит обе пары памяти по очереди.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use ash::vk;
use denoise_model::{ClampParams, FrameAlignment, NoiseCheckParams, TemporalVariant};
use denoise_vulkan::layout::decode_counts;
use denoise_vulkan::{HistoryPrecision, MemoryForm, TemporalDenoiser, TemporalDenoiserConfig};
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration,
};
use support::{Bench, bytes_to_floats, exposure, floats_to_bytes, noise_model, shift, thresholds};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const SLOTS: usize = 3;
/// Два сабмита по три кадра.
const FRAMES: u64 = 6;

fn alignment(frame: u64) -> FrameAlignment {
    if frame == 0 {
        FrameAlignment::AssumedStatic
    } else {
        shift(0.25, 0.5)
    }
}

#[test]
fn rotating_slots_and_batched_frames_give_the_per_frame_result() {
    rotate(TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()));
}

/// То же у кандидата 2: у каждого слота свои вход, черновик и выход «чтения соседей».
#[test]
fn clamp_rotating_slots_and_batched_frames_give_the_per_frame_result() {
    rotate(TemporalVariant::NeighbourhoodClamp(ClampParams::default()));
}

fn rotate(variant: TemporalVariant) {
    let Some(mut reference) = Bench::new(
        WIDTH,
        HEIGHT,
        isp_model::cfa::BayerPattern::RGGB,
        HistoryPrecision::F16,
        variant,
        support::temporal_params(16.0, denoise_model::HistorySampler::Bilinear),
    ) else {
        return;
    };
    let model = noise_model();
    let frames: Vec<Vec<f32>> = (0..FRAMES)
        .map(|frame| {
            let offset = frame as f64 * 0.25;
            reference.noisy_frame(&model, 60 + frame, |x, y| {
                0.15 + 0.05 * ((f64::from(x) + offset) * 0.5).sin() + if y > 30 { 0.1 } else { 0.0 }
            })
        })
        .collect();
    // Эталон: кадр — сабмит, слот 0.
    let mut expected = Vec::new();
    for (frame, values) in frames.iter().enumerate() {
        let facts = reference.facts(thresholds(model), alignment(frame as u64), exposure(100));
        let result = reference.run_gpu(values, &facts).unwrap();
        expected.push((result.output, result.memory.counts().counts().to_vec()));
        reference.advance();
    }

    let context = reference.context.clone();
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let mut denoiser = TemporalDenoiser::new(
        &context,
        &TemporalDenoiserConfig {
            extent,
            frame_slots: SLOTS,
            precision: HistoryPrecision::F16,
            memory_form: MemoryForm::FrameFollowing,
            variant,
            params: reference.params,
        },
    )
    .unwrap();
    let new_planes = || -> Vec<DeviceBuffer> {
        (0..SLOTS)
            .map(|_| DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap())
            .collect()
    };
    // Вход каждого слота; черновик и выход — только для «чтения соседей».
    let planes = new_planes();
    let scratches = new_planes();
    let outputs = new_planes();
    let access = denoiser.access();
    for batch in 0..FRAMES / SLOTS as u64 {
        let first = batch * SLOTS as u64;
        for (slot, plane) in planes.iter().enumerate() {
            plane
                .upload_blocking(&floats_to_bytes(&frames[(first + slot as u64) as usize]))
                .unwrap();
        }
        run_one_shot_blocking(&context, |command_buffer| {
            for (slot, plane) in planes.iter().enumerate() {
                let sequence = first + slot as u64;
                let mut facts = reference.facts(thresholds(model), alignment(sequence), exposure(100));
                facts.sequence.0 = sequence;
                denoiser.prepare_frame(&facts);
                let stage_planes = match access {
                    MosaicStageAccess::InPlace => MosaicStagePlanes::InPlace { mosaic: plane },
                    MosaicStageAccess::ReadNeighbours => MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                        input: plane,
                        scratch: &scratches[slot],
                        output: &outputs[slot],
                    }),
                };
                let frame = MosaicStageFrame {
                    planes: stage_planes,
                    extent,
                    pattern: reference.pattern,
                    frame_slot: slot,
                    stream: StreamGeneration(1),
                    sequence,
                    meaning: &reference.meaning.meaning,
                };
                // Барьер между кадрами, как ставит цепочка V4 вокруг стадии.
                record_compute_pass_dependency(&context, command_buffer);
                denoiser
                    .check(&frame)
                    .and_then(|()| denoiser.record(command_buffer, &frame))
                    .map_err(|error| GpuError::InvalidState {
                        what: error.to_string(),
                    })?;
            }
            Ok(())
        })
        .unwrap();
        for slot in 0..SLOTS {
            denoiser.release_slot_after_fence(slot).unwrap();
        }
        for slot in 0..SLOTS {
            let frame = (first + slot as u64) as usize;
            let written = match access {
                MosaicStageAccess::InPlace => &planes[slot],
                MosaicStageAccess::ReadNeighbours => &outputs[slot],
            };
            let output = bytes_to_floats(&written.read_back_blocking().unwrap());
            let output_bits: Vec<u32> = output.iter().map(|value| value.to_bits()).collect();
            let expected_bits: Vec<u32> = expected[frame].0.iter().map(|value| value.to_bits()).collect();
            assert_eq!(output_bits, expected_bits, "выход кадра {frame}");
        }
        // Карта после последнего кадра сабмита — та же, что у эталона после того же кадра.
        let history = denoiser.latest_history().unwrap();
        let counts: Vec<f32> = decode_counts(&history.counts.read_back_blocking().unwrap())
            .iter()
            .map(|count| count.frames)
            .collect();
        let last = (first + SLOTS as u64 - 1) as usize;
        assert_eq!(counts, expected[last].1, "карта после кадра {last}");
    }
    let most = expected[FRAMES as usize - 1].1.iter().copied().fold(0.0f32, f32::max);
    assert!(most >= 5.0, "слой складывал: {most}");
    support::assert_no_validation_errors(&context);
}
