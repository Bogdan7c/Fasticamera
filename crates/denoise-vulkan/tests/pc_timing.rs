//! Грубая цена слоя на ПК (оба кандидата) (не ворота DN2 — те только на телефоне стендом насыщения): N кадров сложения в одном
//! сабмите, время по стене / N. Запуск вручную:
//! `cargo test -p denoise-vulkan --release --test pc_timing -- --ignored --nocapture`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use std::time::Instant;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::{ClampParams, FrameAlignment, HistorySampler, NoiseCheckParams, TemporalVariant};
use denoise_vulkan::{
    AlignmentReference, HistoryPrecision, MemoryForm, TemporalDenoiser, TemporalDenoiserConfig, TemporalFrameFacts,
};
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use isp_model::cfa::BayerPattern;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration,
};
use support::{DetachedMeaning, exposure, noise_model, shift, stream, temporal_params, thresholds};

const FRAMES: u64 = 20;

#[test]
#[ignore = "замер на ПК вручную"]
fn pc_cost_per_frame() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    for (width, height) in [(4096u32, 3072u32), (4096, 2304)] {
        let extent = vk::Extent2D { width, height };
        let meaning = DetachedMeaning::new(&context, BayerPattern::RGGB, extent);
        let plane_bytes = u64::from(width) * u64::from(height) * 4;
        let plane = DeviceBuffer::new(&context, plane_bytes).unwrap();
        plane
            .upload_blocking(&vec![0u8; (width * height * 4) as usize])
            .unwrap();
        // Черновик и выход «чтения соседей» (у цепочки V4 это её плоскости).
        let scratch = DeviceBuffer::new(&context, plane_bytes).unwrap();
        let output = DeviceBuffer::new(&context, plane_bytes).unwrap();
        for variant in [
            TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
            TemporalVariant::NeighbourhoodClamp(ClampParams::default()),
        ] {
            for precision in HistoryPrecision::ALL {
                for sampler in [
                    HistorySampler::Nearest,
                    HistorySampler::Bilinear,
                    HistorySampler::CatmullRom,
                ] {
                    let mut denoiser = TemporalDenoiser::new(
                        &context,
                        &TemporalDenoiserConfig {
                            extent,
                            frame_slots: 2,
                            precision,
                            memory_form: MemoryForm::FrameFollowing,
                            variant,
                            params: temporal_params(16.0, sampler),
                        },
                    )
                    .unwrap();
                    let run = |denoiser: &mut TemporalDenoiser, first: u64, frames: u64| {
                        run_one_shot_blocking(&context, |command_buffer| {
                            for sequence in first..first + frames {
                                let alignment = if sequence == 0 {
                                    FrameAlignment::AssumedStatic
                                } else {
                                    shift(0.37, -0.21)
                                };
                                denoiser.prepare_frame(&TemporalFrameFacts {
                                    stream: stream(),
                                    sequence: FrameSequence(sequence),
                                    noise: thresholds(noise_model()),
                                    alignment,
                                    alignment_reference: AlignmentReference::PreviousFrame,
                                    exposure: exposure(100),
                                });
                                let planes = match denoiser.access() {
                                    MosaicStageAccess::InPlace => MosaicStagePlanes::InPlace { mosaic: &plane },
                                    MosaicStageAccess::ReadNeighbours => {
                                        MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                                            input: &plane,
                                            scratch: &scratch,
                                            output: &output,
                                        })
                                    }
                                };
                                let frame = MosaicStageFrame {
                                    planes,
                                    extent,
                                    pattern: BayerPattern::RGGB,
                                    frame_slot: (sequence % 2) as usize,
                                    stream: StreamGeneration(1),
                                    sequence,
                                    meaning: &meaning.meaning,
                                };
                                record_compute_pass_dependency(&context, command_buffer);
                                denoiser
                                    .record(command_buffer, &frame)
                                    .map_err(|error| GpuError::InvalidState {
                                        what: error.to_string(),
                                    })?;
                            }
                            Ok(())
                        })
                        .unwrap();
                        for slot in 0..2 {
                            denoiser.release_slot_after_fence(slot).unwrap();
                        }
                    };
                    // Прогрев: начало памяти + пара сложений.
                    run(&mut denoiser, 0, 3);
                    let start = Instant::now();
                    run(&mut denoiser, 3, FRAMES);
                    let per_frame = start.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
                    let name = match variant {
                        TemporalVariant::NoiseModelCheck(_) => "проверка по шуму",
                        TemporalVariant::NeighbourhoodClamp(_) => "зажим к окрестности",
                    };
                    eprintln!("{width}×{height} {name} {precision:?} {sampler:?}: {per_frame:.2} мс/кадр");
                }
            }
        }
    }
}
