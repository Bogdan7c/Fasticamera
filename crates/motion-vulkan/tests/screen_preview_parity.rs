#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "тест паритета ScreenPreview и LiveAlignmentSession на GPU"
)]

mod support;

use camera_contract::geometry::PixelSize;
use camera_motion::image_align::{MosaicOrigin, align as cpu_align};
use camera_motion::{BufferPoint, TargetToReference};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use motion_vulkan::{
    AlignmentSchedule, GpuImageAligner, LiveAlignmentProfile, LiveAlignmentSession, PyramidInput, SourceQueueHandoff,
    screen_preview_align_config,
};
use support::{
    BLACK, Capture, Scene, assert_no_validation_errors, cpu_pyramid, gpu_context_or_skip, render_mosaic,
    worst_corner_diff, worst_truth_error,
};

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 768;

fn shifted(shift: (f64, f64)) -> impl Fn(f64, f64) -> (f64, f64) {
    move |x, y| (x + shift.0, y + shift.1)
}

fn rotated_about_center(angle_deg: f64, shift: (f64, f64)) -> impl Fn(f64, f64) -> (f64, f64) {
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    let (cx, cy) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    move |x, y| {
        let (dx, dy) = (x - cx, y - cy);
        (cx + cos * dx - sin * dy + shift.0, cy + sin * dx + cos * dy + shift.1)
    }
}

#[test]
fn screen_preview_finest_level2_single_stage_and_live_session_parity() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let cap = Capture {
        noise_sigma: 8.0,
        noise_seed: 314,
        ..Capture::clean(WIDTH, HEIGHT)
    };
    let config = screen_preview_align_config(PixelSize::new(WIDTH, HEIGHT));
    assert_eq!(config.finest_level, 2);

    {
        let mut aligner = GpuImageAligner::new(&context, 1).unwrap();
        let ref_samples = render_mosaic(&cap, &Scene::textured(), &|x, y| (x, y));
        let ref_r16 = SyntheticRaw16::new(&context, WIDTH, HEIGHT, &ref_samples).unwrap();

        let mut session = LiveAlignmentSession::new(&context, LiveAlignmentProfile::ScreenPreview).unwrap();
        session
            .build_anchor(
                &ref_r16.source(),
                [BLACK; 4],
                Vec::new(),
                SourceQueueHandoff::AlreadyOwned,
            )
            .unwrap();
        assert!(session.has_anchor());

        let ois_residual = (1.15_f64, -0.85_f64);
        let gyro_seed = TargetToReference::translation(2.20, -1.05);
        let tgt_cap = Capture { noise_seed: 315, ..cap };
        let tgt_shift = render_mosaic(
            &tgt_cap,
            &Scene::textured(),
            &shifted((2.20 + ois_residual.0, -1.05 + ois_residual.1)),
        );
        let tgt_r16 = SyntheticRaw16::new(&context, WIDTH, HEIGHT, &tgt_shift).unwrap();

        let fit_first = session
            .align_to_anchor(
                &tgt_r16.source(),
                [BLACK; 4],
                &gyro_seed,
                Vec::new(),
                SourceQueueHandoff::AlreadyOwned,
            )
            .unwrap();
        let shift_fn = shifted((2.20 + ois_residual.0, -1.05 + ois_residual.1));
        let err_first = worst_truth_error(&fit_first.transform, WIDTH, HEIGHT, &shift_fn);

        let cpu_ref = cpu_pyramid(&ref_samples, WIDTH, HEIGHT, MosaicOrigin::BUFFER_CORNER, &config);
        let cpu_tgt = cpu_pyramid(&tgt_shift, WIDTH, HEIGHT, MosaicOrigin::BUFFER_CORNER, &config);
        let cpu_fit = cpu_align(&cpu_ref, &cpu_tgt, &gyro_seed, &config).unwrap();
        let err_cpu = worst_truth_error(&cpu_fit.transform, WIDTH, HEIGHT, &shift_fn);
        assert!(
            err_first < 0.85 && (err_first - err_cpu).abs() < 0.15,
            "ScreenPreview LiveAlignmentSession на сдвиге: gpu={err_first} px, cpu={err_cpu} px"
        );
        let gpu_ref = aligner
            .build_pyramid_blocking(
                PyramidInput::SampledR16 {
                    source: ref_r16.source(),
                    black_level: [BLACK; 4],
                },
                &config,
            )
            .unwrap();
        let gpu_tgt = aligner
            .build_pyramid_blocking(
                PyramidInput::SampledR16 {
                    source: tgt_r16.source(),
                    black_level: [BLACK; 4],
                },
                &config,
            )
            .unwrap();
        let gpu_fit = aligner
            .align_blocking(
                &gpu_ref,
                &gpu_tgt,
                &gyro_seed,
                &config,
                AlignmentSchedule::SingleStageFromSeed,
            )
            .unwrap();
        let diff_vs_cpu = worst_corner_diff(
            &fit_first.transform,
            &cpu_fit.transform,
            WIDTH,
            HEIGHT,
            MosaicOrigin::BUFFER_CORNER,
        );
        let diff_single = worst_corner_diff(
            &gpu_fit.transform,
            &cpu_fit.transform,
            WIDTH,
            HEIGHT,
            MosaicOrigin::BUFFER_CORNER,
        );
        assert!(
            diff_vs_cpu < 0.15 && diff_single < 0.15,
            "расхождение с CPU при finest_level=2: session={diff_vs_cpu}, align_blocking={diff_single}"
        );

        let rot_samples = render_mosaic(&cap, &Scene::textured(), &rotated_about_center(0.35, (1.4, -0.9)));
        let rot_r16 = SyntheticRaw16::new(&context, WIDTH, HEIGHT, &rot_samples).unwrap();

        let steady_objects = context.live_objects();
        assert!(session.can_promote_current());
        session.promote_current_to_anchor().unwrap();
        assert!(!session.can_promote_current());

        let rot_fit = session
            .align_to_anchor(
                &rot_r16.source(),
                [BLACK; 4],
                &TargetToReference::IDENTITY,
                Vec::new(),
                SourceQueueHandoff::AlreadyOwned,
            )
            .unwrap();
        assert_eq!(
            context.live_objects(),
            steady_objects,
            "установившийся кадр LiveAlignmentSession не должен создавать/удалять объекты Vulkan"
        );
        let rot_from_tgt = rot_fit.transform.map(BufferPoint::new(512.0, 384.0));
        assert!(rot_from_tgt.x.is_finite() && rot_from_tgt.y.is_finite());
        assert!(session.memory_bytes() > 0);
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");
}
