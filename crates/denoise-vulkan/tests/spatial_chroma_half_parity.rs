//! Паритет GPU ↔ CPU и инварианты быстрого половинного варианта `ChromaOnlyHalfRes`:
//! * совпадение всех 4 CFA-раскладок с эталоном `denoise-model` (`< 1e-5`);
//! * оба зелёных отсчёта `G1`/`G2` не изменяются на GPU бит в бит;
//! * нулевые промежуточные буферы (`intermediate_bytes == 0`), 0 ошибок validation и утечек.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use denoise_model::SensorSaturation;
use denoise_model::anchored::ByteCount;
use denoise_model::spatial::cell_transform::bayer_indices;
use denoise_model::spatial::{
    ChromaStrength, DetailPreserve, FreshBoost, LumaStrength, ShadowBoost, SpatialCountInput, SpatialOutcome,
    SpatialParams, SpatialShadowLevel, SpatialVariant, run_spatial_frame,
};
use denoise_model::{ClipPlane, FrameInput, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};
use denoise_vulkan::{SpatialCountBinding, SpatialDenoiser, SpatialDenoiserConfig, SpatialGpuOutcome};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration};

use crate::support::{DetachedMeaning, LAYOUTS, Noise, bytes_to_floats, floats_to_bytes, noise_model, thresholds};

const WIDTH: u32 = 52;
const HEIGHT: u32 = 44;

#[test]
fn chroma_half_gpu_matches_cpu_and_preserves_green_bit_for_bit() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let params = SpatialParams {
        luma_strength: LumaStrength::new(1.5).unwrap(),
        chroma_strength: ChromaStrength::new(3.0).unwrap(),
        shadow_boost: ShadowBoost::new(2.0).unwrap(),
        shadow_level: SpatialShadowLevel::new(0.1).unwrap(),
        detail_preserve: DetailPreserve::new(1.2).unwrap(),
        fresh_boost: FreshBoost::new(1.8).unwrap(),
    };
    let noise = thresholds(noise_model());
    let mut rng = Noise::new(0x9e37_79b9);

    let input_samples: Vec<f32> = (0..HEIGHT)
        .flat_map(|y| {
            let mut row = Vec::with_capacity(WIDTH as usize);
            for x in 0..WIDTH {
                let base = if x > WIDTH / 2 { 0.35 } else { 0.04 };
                let colour_wave = if y & 1 == 0 { 0.02 } else { -0.015 };
                row.push(base + colour_wave + 0.018 * rng.gaussian() as f32);
            }
            row
        })
        .collect();

    let cw = WIDTH / 2;
    let ch = HEIGHT / 2;

    let in_buf = DeviceBuffer::new(&context, (input_samples.len() * 4) as u64).unwrap();
    let scratch_buf = DeviceBuffer::new(&context, (input_samples.len() * 4) as u64).unwrap();
    let out_buf = DeviceBuffer::new(&context, (input_samples.len() * 4) as u64).unwrap();
    in_buf.upload_blocking(&floats_to_bytes(&input_samples)).unwrap();

    for (pattern, layout) in LAYOUTS {
        let meaning = DetachedMeaning::new(&context, pattern, extent);
        let mf = meaning.meaning.facts();
        let geom = PlaneGeometry::new(PixelSize::new(WIDTH, HEIGHT), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
        let gain_vals: Vec<f32> = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| mf.sample_gain(x, y)))
            .collect();
        let clip_vals: Vec<f32> = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| mf.clip_level(x, y)))
            .collect();
        let gains = GainPlane::new(geom, &gain_vals).unwrap();
        let clip = ClipPlane::new(geom, &clip_vals).unwrap();
        let mosaic = MosaicPlane::new(geom, input_samples.clone()).unwrap();

        let (cpu_out, cpu_outcome) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::SingleFrame,
            &params,
        )
        .unwrap();
        assert!(matches!(cpu_outcome, SpatialOutcome::Applied { .. }));

        let mut denoiser = SpatialDenoiser::new(
            &context,
            SpatialDenoiserConfig {
                extent,
                frame_slots: 1,
                variant: SpatialVariant::ChromaOnlyHalfRes,
                params,
                allow_legacy_half_float_counts: false,
            },
        )
        .unwrap();
        assert_eq!(denoiser.memory_bytes().intermediate_images, 0);

        denoiser.prepare_frame(FrameSequence(1), noise, SpatialCountBinding::SingleFrame);
        let frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: &in_buf,
                scratch: &scratch_buf,
                output: &out_buf,
            }),
            extent,
            pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 1,
            meaning: &meaning.meaning,
        };
        denoiser.check(&frame).unwrap();
        run_one_shot_blocking(&context, |cb| {
            denoiser.record(cb, &frame).unwrap();
            Ok(())
        })
        .unwrap();
        assert!(matches!(
            denoiser.last_outcome(),
            SpatialGpuOutcome::Processed(SpatialOutcome::Applied { .. })
        ));
        denoiser.release_slot_after_fence(0).unwrap();

        let gpu_out = bytes_to_floats(&out_buf.read_back_blocking().unwrap());
        let max_diff = gpu_out
            .iter()
            .zip(cpu_out.values())
            .map(|(&g, &c)| (g - c).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff < 1e-5,
            "{layout:?} SingleFrame: GPU vs CPU diff = {max_diff:e}"
        );

        // Смешанная карта счётов [1, 2, 3, 16]: проверяем паритет Smart Chroma и бит-в-бит зелёных при n_eff >= 3.0.
        let mut counts_byte = Vec::with_capacity((cw * ch) as usize);
        let mut hf_words = Vec::with_capacity((WIDTH * HEIGHT / 2) as usize);
        let count_levels = [1.0_f32, 2.0, 3.0, 16.0];
        let count_f16_bits = [0x3c00_u32, 0x4000, 0x4200, 0x4c00];
        for y in 0..HEIGHT {
            for cx in 0..cw {
                let k = (cx as usize) % 4;
                if y == 0 {
                    // Заполняем `counts_byte` ровно 1 раз per cell при первой паре y.
                }
                let bits = count_f16_bits[k];
                hf_words.push(bits | (bits << 16));
            }
        }
        for _cy in 0..ch {
            for cx in 0..cw {
                counts_byte.push(ByteCount::encode(
                    count_levels[(cx as usize) % 4],
                    SensorSaturation::Unsaturated,
                ));
            }
        }
        let hf_bytes: Vec<u8> = hf_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let count_buf = DeviceBuffer::new(&context, hf_bytes.len() as u64).unwrap();
        count_buf.upload_blocking(&hf_bytes).unwrap();

        let (cpu_mixed, _) = run_spatial_frame(
            SpatialVariant::ChromaOnlyHalfRes,
            &FrameInput {
                mosaic: &mosaic,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            SpatialCountInput::CellByteCounts {
                counts: &counts_byte,
                cell_width: cw,
                cell_height: ch,
            },
            &params,
        )
        .unwrap();

        let mut denoiser_mixed = SpatialDenoiser::new(
            &context,
            SpatialDenoiserConfig {
                extent,
                frame_slots: 1,
                variant: SpatialVariant::ChromaOnlyHalfRes,
                params,
                allow_legacy_half_float_counts: true,
            },
        )
        .unwrap();
        denoiser_mixed.prepare_frame(
            FrameSequence(2),
            noise,
            SpatialCountBinding::LegacyHalfFloatBuffer(&count_buf),
        );
        let frame_mixed = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: &in_buf,
                scratch: &scratch_buf,
                output: &out_buf,
            }),
            extent,
            pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 2,
            meaning: &meaning.meaning,
        };
        denoiser_mixed.check(&frame_mixed).unwrap();
        run_one_shot_blocking(&context, |cb| {
            denoiser_mixed.record(cb, &frame_mixed).unwrap();
            Ok(())
        })
        .unwrap();
        denoiser_mixed.release_slot_after_fence(0).unwrap();

        let gpu_mixed = bytes_to_floats(&out_buf.read_back_blocking().unwrap());
        let max_diff_mixed = gpu_mixed
            .iter()
            .zip(cpu_mixed.values())
            .map(|(&g, &c)| (g - c).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff_mixed < 1e-4,
            "{layout:?} mixed n_eff: GPU vs CPU diff = {max_diff_mixed:e}"
        );

        let [_, ig1, ig2, _] = bayer_indices(layout);
        let cell_offsets = [(0_u32, 0_u32), (1, 0), (0, 1), (1, 1)];
        for cy in 0..ch {
            for cx in 0..cw {
                if (cx as usize) % 4 >= 2 {
                    for idx in [ig1, ig2] {
                        let (ox, oy) = cell_offsets[idx];
                        let p = ((cy * 2 + oy) * WIDTH + (cx * 2 + ox)) as usize;
                        assert_eq!(
                            gpu_mixed[p].to_bits(),
                            input_samples[p].to_bits(),
                            "{layout:?}: при n_eff >= 3.0 зелёный отсчёт ({cx},{cy},{idx}) изменился"
                        );
                    }
                }
            }
        }
    }

    drop(in_buf);
    drop(scratch_buf);
    drop(out_buf);
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
