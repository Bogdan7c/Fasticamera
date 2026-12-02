//! Паритет GPU ↔ CPU и границы ошибок стадии коррекции горячих/холодных/статических пикселей.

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
use denoise_model::hot_pixels::{
    ColdSigma, HotPixelOutcome, HotPixelParams, HotSigma, PointProtectSigma, StaticDefectMap, run_hot_pixel_correction,
};
use denoise_model::{ClipPlane, FrameInput, GainPlane, MosaicPlane, NoiseThresholds, PlaneGeometry, PlaneOrigin};
use denoise_vulkan::{HotPixelConfig, HotPixelCorrector, HotPixelCreateError, HotPixelGpuOutcome, HotPixelRefusal};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::live_objects::LiveObjectKind;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration,
};
use noise_model::NoModelReason;

use crate::support::{
    DetachedMeaning, LAYOUTS, Noise, Shading, bytes_to_floats, floats_to_bytes, noise_model, thresholds,
};

const WIDTH: u32 = 48;
const HEIGHT: u32 = 36;

#[inline]
fn idx(x: u32, y: u32) -> usize {
    (y * WIDTH + x) as usize
}

#[test]
fn hot_pixel_lifecycle_and_refusals() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let before_err = context.live_objects();
    let bad = HotPixelCorrector::new(
        &context,
        HotPixelConfig {
            extent: vk::Extent2D { width: 33, height: 32 },
            frame_slots: 2,
            static_defect_map: None,
        },
    );
    assert!(matches!(bad, Err(HotPixelCreateError::Extent(_))));
    assert_eq!(context.live_objects(), before_err);

    let bad_map = HotPixelCorrector::new(
        &context,
        HotPixelConfig {
            extent,
            frame_slots: 2,
            static_defect_map: Some(StaticDefectMap::new("cam_test", PixelSize::new(32, 32), vec![]).unwrap()),
        },
    );
    assert!(matches!(
        bad_map,
        Err(HotPixelCreateError::StaticMapExtentMismatch { .. })
    ));
    assert_eq!(context.live_objects(), before_err);

    let before = context.live_objects();
    let mut corrector = HotPixelCorrector::new(
        &context,
        HotPixelConfig {
            extent,
            frame_slots: 2,
            static_defect_map: None,
        },
    )
    .expect("HotPixelCorrector создан");
    let after = context.live_objects();
    assert_eq!(
        after.count(LiveObjectKind::Pipeline) - before.count(LiveObjectKind::Pipeline),
        1
    );
    assert_eq!(*corrector.last_outcome(), HotPixelGpuOutcome::NoFrameYet);
    assert!(corrector.memory_bytes() >= 2 * 64 + 4);
    assert_eq!(corrector.access(), MosaicStageAccess::ReadNeighbours);

    let meaning = DetachedMeaning::new(&context, isp_model::cfa::BayerPattern::BGGR, extent);
    let plane_in = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let plane_out = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let scratch = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let frame = MosaicStageFrame {
        planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: &plane_in,
            scratch: &scratch,
            output: &plane_out,
        }),
        meaning: &meaning.meaning,
        extent,
        pattern: isp_model::cfa::BayerPattern::BGGR,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    assert_eq!(corrector.refusal_for(&frame), Err(HotPixelRefusal::FactsMissing));

    corrector.prepare_frame(FrameSequence(2), thresholds(noise_model()), true);
    assert_eq!(
        corrector.refusal_for(&frame),
        Err(HotPixelRefusal::FactsForAnotherFrame { prepared: 2, frame: 1 })
    );
    support::assert_no_validation_errors(&context);
}

#[test]
fn hot_pixel_gpu_matches_cpu_across_layouts_features_and_bypasses() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let shading = Shading::Map(support::lens_map::steep_map());
    let static_map = StaticDefectMap::new("cam_test", PixelSize::new(WIDTH, HEIGHT), vec![(10, 11), (0, 0)]).unwrap();
    let params = HotPixelParams {
        hot_sigma: HotSigma::new(6.0).unwrap(),
        cold_sigma: ColdSigma::new(7.0).unwrap(),
        point_protect_sigma: PointProtectSigma::new(3.5).unwrap(),
    };

    let plane_in = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let plane_out = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();
    let scratch = DeviceBuffer::new(&context, u64::from(WIDTH * HEIGHT * 4)).unwrap();

    for (pattern, layout) in LAYOUTS {
        let mut corrector = HotPixelCorrector::new(
            &context,
            HotPixelConfig {
                extent,
                frame_slots: 2,
                static_defect_map: Some(static_map.clone()),
            },
        )
        .unwrap();
        corrector.set_params(params);

        let meaning = DetachedMeaning::with_shading(&context, pattern, extent, &shading);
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

        let mut rng = Noise::new(0x55aa + u64::from(layout as u8));
        let mut values = vec![0.0_f32; geom.sample_count()];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let bg = 0.08 + 0.01 * ((x as f32 * 0.15).sin()) + 0.002 * rng.gaussian() as f32;
                values[idx(x, y)] = bg;
            }
        }
        // Горячий и холодный дефекты, плюс оптически поддержанная диагональная звезда в (18, 18) и пересвет.
        values[idx(22, 16)] += 0.45;
        values[idx(28, 22)] = -0.35;
        values[idx(10, 11)] += 0.02;
        values[idx(18, 18)] = 0.65;
        values[idx(17, 17)] = 0.42;
        values[idx(19, 19)] = 0.39;
        values[idx(6, 6)] = clip.level(6, 6).level() + 0.05;
        values[idx(7, 6)] = clip.level(7, 6).level() + 0.05;

        let cpu_plane = MosaicPlane::new(geom, values.clone()).unwrap();
        let th = thresholds(noise_model());
        let (cpu_out, cpu_outcome) = run_hot_pixel_correction(
            &FrameInput {
                mosaic: &cpu_plane,
                gains: &gains,
                clip: &clip,
            },
            &th,
            Some(&static_map),
            &params,
        )
        .unwrap();
        assert!(matches!(
            cpu_outcome,
            HotPixelOutcome::Applied {
                static_map_used: true,
                ..
            }
        ));

        plane_in.upload_blocking(&floats_to_bytes(&values)).unwrap();
        plane_out
            .upload_blocking(&floats_to_bytes(&vec![99.0; values.len()]))
            .unwrap();
        corrector.prepare_frame(FrameSequence(1), th, true);
        let stage_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: &plane_in,
                scratch: &scratch,
                output: &plane_out,
            }),
            meaning: &meaning.meaning,
            extent,
            pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 1,
        };
        corrector.check(&stage_frame).unwrap();
        run_one_shot_blocking(&context, |cmd| {
            corrector.record(cmd, &stage_frame).unwrap();
            Ok(())
        })
        .unwrap();
        corrector.release_slot_after_fence(0).unwrap();
        assert_eq!(
            *corrector.last_outcome(),
            HotPixelGpuOutcome::Applied { static_map_used: true }
        );

        let gpu_out = bytes_to_floats(&plane_out.read_back_blocking().unwrap());
        let mut max_diff = 0.0_f32;
        for (i, (&g, &c)) in gpu_out.iter().zip(cpu_out.values()).enumerate() {
            max_diff = max_diff.max((g - c).abs());
            assert!((g - c).abs() < 1e-5, "{layout:?} idx {i}: gpu={g} cpu={c}");
        }
        assert!(max_diff < 1e-5, "{layout:?}: max_diff={max_diff}");
        assert_eq!(gpu_out[idx(6, 6)], values[idx(6, 6)]);
        assert_eq!(gpu_out[idx(18, 18)], values[idx(18, 18)]);
        assert!(gpu_out[idx(22, 16)] < 0.15);
        assert!(gpu_out[idx(28, 22)] > 0.0);

        // Пропуск при отсутствии модели шума — выход = вход бит-в-бит.
        let unavail = NoiseThresholds::from_outcome(noise_model::NoiseModelOutcome::Unavailable(
            NoModelReason::ProfileAbsent,
        ));
        corrector.prepare_frame(FrameSequence(2), unavail, true);
        let stage_frame_bypass = MosaicStageFrame {
            frame_slot: 1,
            sequence: 2,
            ..stage_frame
        };
        run_one_shot_blocking(&context, |cmd| {
            corrector.record(cmd, &stage_frame_bypass).unwrap();
            Ok(())
        })
        .unwrap();
        corrector.release_slot_after_fence(1).unwrap();
        assert_eq!(
            *corrector.last_outcome(),
            HotPixelGpuOutcome::Bypassed(NoModelReason::ProfileAbsent)
        );
        let gpu_bypass = bytes_to_floats(&plane_out.read_back_blocking().unwrap());
        assert_eq!(
            gpu_bypass.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            values.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
    }

    support::assert_no_validation_errors(&context);
}
