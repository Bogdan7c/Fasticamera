#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "тесты паритета совмещения GPU и CPU + отказов"
)]

mod support;

use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::ids::CameraId;
use camera_motion::image_align::{MosaicOrigin, MosaicView, TileState, align as cpu_align};
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameStamp, FrameTiming, FrameTimingParts, GyroAxes,
    ImageAlignConfig, ImageFailure, MotionAnswer, MotionConfig, MotionEstimator, NoMotionReason, OpticalStabilization,
    StreamEpoch, StreamKey, TargetToReference,
};
use gpu_vulkan::saturation::HostRawFrame;
use motion_vulkan::{AlignmentSchedule, GpuImageAligner, MotionVulkanError, PyramidInput};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};

use support::{
    BLACK, Capture, Scene, assert_no_validation_errors, config_with_levels, cpu_pyramid, gpu_context_or_skip,
    pack_raw10, render_mosaic, worst_corner_diff, worst_truth_error,
};

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 768;
const LEVELS: u32 = 4;
const TRUE_SHIFT: (f64, f64) = (3.37, -1.82);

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

fn yaw_homography(angle_mrad: f64, focal_px: f64) -> TargetToReference {
    let (sin, cos) = (angle_mrad * 1e-3).sin_cos();
    let (cx, cy) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    // T = C * R_y * C^{-1}
    let rx = [[cos, 0.0, focal_px * sin], [0.0, 1.0, 0.0], [-sin / focal_px, 0.0, cos]];
    let c = [[1.0, 0.0, cx], [0.0, 1.0, cy], [0.0, 0.0, 1.0]];
    let ci = [[1.0, 0.0, -cx], [0.0, 1.0, -cy], [0.0, 0.0, 1.0]];
    let mul = |a: [[f64; 3]; 3], b: [[f64; 3]; 3]| -> [[f64; 3]; 3] {
        let mut out = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        out
    };
    TargetToReference {
        matrix: mul(c, mul(rx, ci)),
    }
}

#[allow(clippy::too_many_arguments, reason = "тестовый хелпер пары пирамид")]
fn build_pair_raw10(
    context: &gpu_vulkan::context::GpuContext,
    aligner: &mut GpuImageAligner,
    cap_ref: &Capture,
    cap_tgt: &Capture,
    scene: &Scene,
    tgt_map: &dyn Fn(f64, f64) -> (f64, f64),
    origin: MosaicOrigin,
    config: &ImageAlignConfig,
) -> (
    camera_motion::image_align::LumaPyramid,
    camera_motion::image_align::LumaPyramid,
    motion_vulkan::GpuLumaPyramid,
    motion_vulkan::GpuLumaPyramid,
) {
    let ref_s = render_mosaic(cap_ref, scene, &|x, y| {
        (x + f64::from(origin.left), y + f64::from(origin.top))
    });
    let tgt_s = render_mosaic(cap_tgt, scene, tgt_map);
    let cpu_ref = cpu_pyramid(&ref_s, cap_ref.width, cap_ref.height, origin, config);
    let cpu_tgt = cpu_pyramid(&tgt_s, cap_tgt.width, cap_tgt.height, origin, config);

    let gpu_ref = if origin == MosaicOrigin::BUFFER_CORNER && cap_ref.width.is_multiple_of(4) {
        let raw = pack_raw10(cap_ref.width, cap_ref.height, &ref_s);
        let frame = HostRawFrame::new(context, cap_ref.width, cap_ref.height, (cap_ref.width / 4) * 5, &raw).unwrap();
        aligner
            .build_pyramid_blocking(
                PyramidInput::PackedRaw10 {
                    source: frame.source(),
                    black_level: [BLACK; 4],
                },
                config,
            )
            .unwrap()
    } else {
        aligner
            .build_pyramid_blocking(
                PyramidInput::UnpackedU16(MosaicView {
                    samples: &ref_s,
                    width: cap_ref.width,
                    height: cap_ref.height,
                    row_stride: cap_ref.width,
                    black_level: [BLACK; 4],
                    origin,
                }),
                config,
            )
            .unwrap()
    };

    let gpu_tgt = if origin == MosaicOrigin::BUFFER_CORNER && cap_tgt.width.is_multiple_of(4) {
        let raw = pack_raw10(cap_tgt.width, cap_tgt.height, &tgt_s);
        let frame = HostRawFrame::new(context, cap_tgt.width, cap_tgt.height, (cap_tgt.width / 4) * 5, &raw).unwrap();
        aligner
            .build_pyramid_blocking(
                PyramidInput::PackedRaw10 {
                    source: frame.source(),
                    black_level: [BLACK; 4],
                },
                config,
            )
            .unwrap()
    } else {
        aligner
            .build_pyramid_blocking(
                PyramidInput::UnpackedU16(MosaicView {
                    samples: &tgt_s,
                    width: cap_tgt.width,
                    height: cap_tgt.height,
                    row_stride: cap_tgt.width,
                    black_level: [BLACK; 4],
                    origin,
                }),
                config,
            )
            .unwrap()
    };

    (cpu_ref, cpu_tgt, gpu_ref, gpu_tgt)
}

#[test]
fn gpu_alignment_matches_cpu_across_scenarios_and_both_schedules() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    {
        let mut aligner = GpuImageAligner::new(&context, 1).unwrap();
        let cfg = config_with_levels(LEVELS, 1);
        let scene = Scene::textured();
        let cap = Capture::clean(WIDTH, HEIGHT);

        // 1. Дробный сдвиг с единичной подсказки.
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &cap,
            &cap,
            &scene,
            &shifted(TRUE_SHIFT),
            MosaicOrigin::BUFFER_CORNER,
            &cfg,
        );
        let cpu_fit = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
        for sched in [AlignmentSchedule::CoarseThenFine, AlignmentSchedule::FullTwoStage] {
            let gpu_fit = aligner
                .align_blocking(&gr, &gt, &TargetToReference::IDENTITY, &cfg, sched)
                .unwrap();
            let diff = worst_corner_diff(
                &cpu_fit.transform,
                &gpu_fit.transform,
                WIDTH,
                HEIGHT,
                MosaicOrigin::BUFFER_CORNER,
            );
            let truth_err = worst_truth_error(&gpu_fit.transform, WIDTH, HEIGHT, &shifted(TRUE_SHIFT));
            assert!(diff <= 0.05, "{sched:?} fraction shift diff={diff}");
            assert!(truth_err <= 0.06, "{sched:?} truth_err={truth_err}");
        }

        // 2. Точная подсказка остаётся точной, а промах на 5 px дотягивается.
        for seed in [
            TargetToReference::translation(TRUE_SHIFT.0, TRUE_SHIFT.1),
            TargetToReference::translation(TRUE_SHIFT.0 + 5.0, TRUE_SHIFT.1 - 3.5),
        ] {
            let cpu_fit = cpu_align(&cr, &ct, &seed, &cfg).unwrap();
            for sched in [AlignmentSchedule::CoarseThenFine, AlignmentSchedule::FullTwoStage] {
                let gpu_fit = aligner.align_blocking(&gr, &gt, &seed, &cfg, sched).unwrap();
                let diff = worst_corner_diff(
                    &cpu_fit.transform,
                    &gpu_fit.transform,
                    WIDTH,
                    HEIGHT,
                    MosaicOrigin::BUFFER_CORNER,
                );
                assert!(diff <= 0.05, "{sched:?} seed diff={diff}");
            }
        }

        // 3. Малый поворот 0.3°, большой крен 1.6° и перспектива (рыскание 3 мрад).
        for (label, truth_fn) in [
            (
                "roll_0.3",
                Box::new(rotated_about_center(0.3, (1.5, -1.2))) as Box<dyn Fn(f64, f64) -> (f64, f64)>,
            ),
            (
                "roll_1.6",
                Box::new(rotated_about_center(1.6, (2.1, -1.4))) as Box<dyn Fn(f64, f64) -> (f64, f64)>,
            ),
            (
                "yaw_3mrad",
                Box::new(|x: f64, y: f64| {
                    let h = yaw_homography(3.0, 900.0);
                    let p = h.map(camera_motion::BufferPoint::new(x, y));
                    (p.x, p.y)
                }),
            ),
        ] {
            let (cr, ct, gr, gt) = build_pair_raw10(
                &context,
                &mut aligner,
                &cap,
                &cap,
                &scene,
                truth_fn.as_ref(),
                MosaicOrigin::BUFFER_CORNER,
                &cfg,
            );
            let cpu_fit = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
            for sched in [AlignmentSchedule::CoarseThenFine, AlignmentSchedule::FullTwoStage] {
                let gpu_fit = aligner
                    .align_blocking(&gr, &gt, &TargetToReference::IDENTITY, &cfg, sched)
                    .unwrap();
                let diff = worst_corner_diff(
                    &cpu_fit.transform,
                    &gpu_fit.transform,
                    WIDTH,
                    HEIGHT,
                    MosaicOrigin::BUFFER_CORNER,
                );
                assert!(diff <= 0.08, "{label} {sched:?}: diff={diff}");
            }
        }

        // 4. Высокий шум ISO (sigma = 6), штатив с независимым шумом, жёсткая яркость + полосы + наклон + засветка.
        let iso_ref = Capture {
            noise_sigma: 6.0,
            noise_seed: 10,
            ..cap
        };
        let iso_tgt = Capture {
            noise_sigma: 6.0,
            noise_seed: 11,
            ..cap
        };
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &iso_ref,
            &iso_tgt,
            &scene,
            &shifted(TRUE_SHIFT),
            MosaicOrigin::BUFFER_CORNER,
            &cfg,
        );
        let cpu_iso = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
        for sched in [AlignmentSchedule::CoarseThenFine, AlignmentSchedule::FullTwoStage] {
            let gpu_iso = aligner
                .align_blocking(&gr, &gt, &TargetToReference::IDENTITY, &cfg, sched)
                .unwrap();
            let diff = worst_corner_diff(
                &cpu_iso.transform,
                &gpu_iso.transform,
                WIDTH,
                HEIGHT,
                MosaicOrigin::BUFFER_CORNER,
            );
            assert!(diff <= 0.08, "iso {sched:?}: diff={diff}");
        }

        let tripod_ref = Capture {
            noise_sigma: 6.0,
            noise_seed: 31,
            ..cap
        };
        let tripod_tgt = Capture {
            noise_sigma: 6.0,
            noise_seed: 32,
            ..cap
        };
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &tripod_ref,
            &tripod_tgt,
            &scene,
            &shifted((0.0, 0.0)),
            MosaicOrigin::BUFFER_CORNER,
            &cfg,
        );
        let cpu_tripod = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
        let gpu_tripod = aligner
            .align_blocking(
                &gr,
                &gt,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine,
            )
            .unwrap();
        let tripod_diff = worst_corner_diff(
            &cpu_tripod.transform,
            &gpu_tripod.transform,
            WIDTH,
            HEIGHT,
            MosaicOrigin::BUFFER_CORNER,
        );
        assert!(tripod_diff <= 0.08, "tripod diff={tripod_diff}");

        let harsh = Capture {
            brightness_gain: 1.4,
            additive_glare: 60.0,
            vertical_gain_tilt: 0.4,
            stripe_gain: 1.1,
            ..cap
        };
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &cap,
            &harsh,
            &scene,
            &shifted(TRUE_SHIFT),
            MosaicOrigin::BUFFER_CORNER,
            &cfg,
        );
        let cpu_harsh = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
        for sched in [AlignmentSchedule::CoarseThenFine, AlignmentSchedule::FullTwoStage] {
            let gpu_harsh = aligner
                .align_blocking(&gr, &gt, &TargetToReference::IDENTITY, &cfg, sched)
                .unwrap();
            let diff = worst_corner_diff(
                &cpu_harsh.transform,
                &gpu_harsh.transform,
                WIDTH,
                HEIGHT,
                MosaicOrigin::BUFFER_CORNER,
            );
            assert!(diff <= 0.08, "harsh {sched:?}: diff={diff}");
        }

        // 5. Движущаяся заплатка: выбросы совпадают, глобальный ответ не уезжает.
        let (tile_w, tile_h) = (f64::from(WIDTH) / 6.0, f64::from(HEIGHT) / 4.0);
        let (left, top, right, bottom) = (2.0 * tile_w, tile_h, 4.0 * tile_w, 2.0 * tile_h);
        let patch_map = |x: f64, y: f64| {
            if x >= left && x < right && y >= top && y < bottom {
                (x + TRUE_SHIFT.0 + 8.0, y + TRUE_SHIFT.1 + 5.0)
            } else {
                (x + TRUE_SHIFT.0, y + TRUE_SHIFT.1)
            }
        };
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &cap,
            &cap,
            &scene,
            &patch_map,
            MosaicOrigin::BUFFER_CORNER,
            &cfg,
        );
        let cpu_patch = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
        let gpu_patch = aligner
            .align_blocking(
                &gr,
                &gt,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine,
            )
            .unwrap();
        let err = worst_truth_error(&gpu_patch.transform, WIDTH, HEIGHT, &shifted(TRUE_SHIFT));
        assert!(err < 0.09, "patch truth err={err}");
        assert_eq!(gpu_patch.evidence.inlier_tiles, cpu_patch.evidence.inlier_tiles);
        for (c_t, g_t) in cpu_patch.tiles.iter().zip(gpu_patch.tiles.iter()) {
            assert_eq!(
                matches!(c_t.state, TileState::Outlier { .. }),
                matches!(g_t.state, TileState::Outlier { .. })
            );
        }

        // 6. Мелкая фактура при `finest_level = 0` (путь ограничения шума по остаткам).
        let cfg0 = config_with_levels(3, 0);
        let fine_ref = Capture {
            noise_sigma: 1.0,
            noise_seed: 3,
            ..cap
        };
        let fine_tgt = Capture {
            noise_sigma: 1.0,
            noise_seed: 4,
            ..cap
        };
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &fine_ref,
            &fine_tgt,
            &Scene::fine_textured(),
            &shifted((0.5, 0.5)),
            MosaicOrigin::BUFFER_CORNER,
            &cfg0,
        );
        let cpu_fine = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg0).unwrap();
        let gpu_fine = aligner
            .align_blocking(
                &gr,
                &gt,
                &TargetToReference::IDENTITY,
                &cfg0,
                AlignmentSchedule::CoarseThenFine,
            )
            .unwrap();
        let diff = worst_corner_diff(
            &cpu_fine.transform,
            &gpu_fine.transform,
            WIDTH,
            HEIGHT,
            MosaicOrigin::BUFFER_CORNER,
        );
        assert!(diff <= 0.05, "fine_textured diff={diff}");

        // 7. Ненулевой `MosaicOrigin`: вырезка выравнивается в координатах буфера.
        let origin = MosaicOrigin { left: 512, top: 256 };
        let (sin, cos) = 0.3_f64.to_radians().sin_cos();
        let truth_buf = move |x: f64, y: f64| {
            let (dx, dy) = (x - 2048.0, y - 1536.0);
            (2048.0 + cos * dx - sin * dy + 1.2, 1536.0 + sin * dx + cos * dy - 0.7)
        };
        let (cr, ct, gr, gt) = build_pair_raw10(
            &context,
            &mut aligner,
            &cap,
            &cap,
            &scene,
            &move |x, y| truth_buf(x + f64::from(origin.left), y + f64::from(origin.top)),
            origin,
            &cfg,
        );
        let cpu_crop = cpu_align(&cr, &ct, &TargetToReference::IDENTITY, &cfg).unwrap();
        let gpu_crop = aligner
            .align_blocking(
                &gr,
                &gt,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine,
            )
            .unwrap();
        let diff = worst_corner_diff(&cpu_crop.transform, &gpu_crop.transform, WIDTH, HEIGHT, origin);
        assert!(diff <= 0.08, "crop origin diff={diff}");
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");
}

#[test]
fn gpu_alignment_matches_all_cpu_refusals_and_blur_limit_integration() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    {
        let mut aligner = GpuImageAligner::new(&context, 1).unwrap();
        let cfg = config_with_levels(LEVELS, 1);

        let upload = |aligner: &mut GpuImageAligner, samples: &[u16], w: u32, h: u32, c: &ImageAlignConfig| {
            aligner.build_pyramid_blocking(
                PyramidInput::UnpackedU16(MosaicView {
                    samples,
                    width: w,
                    height: h,
                    row_stride: w,
                    black_level: [BLACK; 4],
                    origin: MosaicOrigin::BUFFER_CORNER,
                }),
                c,
            )
        };

        // Плоский кадр, шумный плоский, пересвеченный опорный и одна полоса фактуры.
        let flat = vec![200_u16; (WIDTH * HEIGHT) as usize];
        let g_flat = upload(&mut aligner, &flat, WIDTH, HEIGHT, &cfg).unwrap();
        assert!(matches!(
            aligner.align_blocking(
                &g_flat,
                &g_flat,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine
            ),
            Err(MotionVulkanError::Align(ImageFailure::TooFewInliers {
                inliers: 0,
                usable: 0,
                total: 24
            }))
        ));

        let cap = Capture::clean(WIDTH, HEIGHT);
        let tex_s = render_mosaic(&cap, &Scene::textured(), &|x, y| (x, y));
        let clipped = vec![1023_u16; (WIDTH * HEIGHT) as usize];
        let g_tex = upload(&mut aligner, &tex_s, WIDTH, HEIGHT, &cfg).unwrap();
        let g_clip = upload(&mut aligner, &clipped, WIDTH, HEIGHT, &cfg).unwrap();
        assert!(matches!(
            aligner.align_blocking(
                &g_clip,
                &g_tex,
                &TargetToReference::translation(7.5, -3.25),
                &cfg,
                AlignmentSchedule::CoarseThenFine
            ),
            Err(MotionVulkanError::Align(ImageFailure::TooFewInliers {
                inliers: 0,
                usable: 0,
                total: 24
            }))
        ));

        // Полоса фактуры только в одном ряду плиток (192..384):
        // при запрещённом 2-DOF фолбэке -> TooFewInliers; при разрешённом -> Translation.
        let mut band_s = tex_s.clone();
        for (i, v) in band_s.iter_mut().enumerate() {
            let y = i as u32 / WIDTH;
            if !(192..384).contains(&y) {
                *v = 200;
            }
        }
        let g_band = upload(&mut aligner, &band_s, WIDTH, HEIGHT, &cfg).unwrap();
        let mut cfg_no_trans = cfg;
        cfg_no_trans.allow_translation_fallback = false;
        assert!(matches!(
            aligner.align_blocking(
                &g_band,
                &g_band,
                &TargetToReference::IDENTITY,
                &cfg_no_trans,
                AlignmentSchedule::CoarseThenFine
            ),
            Err(MotionVulkanError::Align(ImageFailure::TooFewInliers {
                usable: 6,
                total: 24,
                ..
            }))
        ));
        let band_fit = aligner
            .align_blocking(
                &g_band,
                &g_band,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine,
            )
            .expect("при включённом 2-DOF фолбэке полоса из 6 плиток даёт перенос Translation");
        assert_eq!(band_fit.evidence.usable_tiles, 6);
        assert_eq!(band_fit.evidence.inlier_tiles, 6);
        let band_diff = worst_corner_diff(
            &band_fit.transform,
            &TargetToReference::IDENTITY,
            WIDTH,
            HEIGHT,
            MosaicOrigin::BUFFER_CORNER,
        );
        assert!(band_diff <= 0.10, "ошибка 2-DOF фолбэка на полосе: {band_diff:.4} px");

        // SizeMismatch, FrameTooSmall, InvalidSettings, PyramidSettingsMismatch.
        let small = vec![200_u16; 512 * 512];
        let g_small = upload(&mut aligner, &small, 512, 512, &cfg).unwrap();
        assert!(matches!(
            aligner.align_blocking(
                &g_tex,
                &g_small,
                &TargetToReference::IDENTITY,
                &cfg,
                AlignmentSchedule::CoarseThenFine
            ),
            Err(MotionVulkanError::Align(ImageFailure::SizeMismatch))
        ));
        assert!(matches!(
            upload(&mut aligner, &flat, 15, 16, &cfg),
            Err(MotionVulkanError::Align(ImageFailure::FrameTooSmall))
        ));
        let bad_cfg = ImageAlignConfig { levels: 0, ..cfg };
        assert!(matches!(
            aligner.align_blocking(
                &g_tex,
                &g_tex,
                &TargetToReference::IDENTITY,
                &bad_cfg,
                AlignmentSchedule::CoarseThenFine
            ),
            Err(MotionVulkanError::Align(ImageFailure::InvalidSettings(_)))
        ));
        let other_cfg = config_with_levels(3, 1);
        assert!(matches!(
            aligner.align_blocking(
                &g_tex,
                &g_tex,
                &TargetToReference::IDENTITY,
                &other_cfg,
                AlignmentSchedule::CoarseThenFine
            ),
            Err(MotionVulkanError::Align(ImageFailure::PyramidSettingsMismatch))
        ));

        // Связка с `MotionEstimator::prepare_gyro_seed` + GPU `align_blocking` + `resolve_with_prepared_seed` (#14).
        let mut m_cfg = MotionConfig {
            image: cfg,
            ..MotionConfig::default()
        };
        m_cfg.limits.max_center_shift_px = 256.0;
        m_cfg.limits.max_exposure_blur_px = 20.0;
        let geom = CameraGeometry::new(CameraGeometrySpec {
            focal_px: 1000.0,
            principal_point: BufferPoint::new(f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0),
            gyro_axes: GyroAxes::from_matrix([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]).unwrap(),
            clock_offset: ClockOffset::ZERO,
            stabilization: OpticalStabilization::Absent,
        })
        .unwrap();
        let est = MotionEstimator::new(m_cfg, geom).unwrap();
        let stream = StreamKey {
            camera: CameraId::new("2").unwrap(),
            epoch: StreamEpoch(1),
        };
        let make_stamp = |start_ns: i64, exposure_ms: u64| FrameStamp {
            stream: stream.clone(),
            timing: FrameTiming::new(FrameTimingParts {
                exposure_start: SensorTimestamp::from_nanos(start_ns),
                exposure: Duration::from_millis(exposure_ms),
                readout_skew: Duration::from_millis(10),
                rows: HEIGHT,
            })
            .unwrap(),
        };
        let gyro: Vec<GyroSample> = (0..=40)
            .map(|i| GyroSample {
                time: BoottimeNanos::from_nanos(980_000_000 + i * 2_500_000),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.0,
                    y_rad_per_s: 2.4,
                    z_rad_per_s: 0.0,
                },
            })
            .collect();

        let smear = est.prepare_gyro_seed(&make_stamp(1_000_000_000, 16), &make_stamp(1_016_666_667, 16), &gyro);
        assert!(matches!(
            smear,
            Err(MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur { .. }))
        ));

        let sharp_seed = est
            .prepare_gyro_seed(&make_stamp(1_000_000_000, 1), &make_stamp(1_016_666_667, 1), &gyro)
            .expect("короткая 1 мс выдержка не смазана");
        let seed_tf = sharp_seed.seed();
        let tgt_shifted_s = render_mosaic(&cap, &Scene::textured(), &|x, y| {
            let p = seed_tf.map(BufferPoint::new(x, y));
            (p.x + 1.25, p.y - 0.75)
        });
        let g_tgt = upload(&mut aligner, &tgt_shifted_s, WIDTH, HEIGHT, &cfg).unwrap();
        let gpu_fit = aligner
            .align_blocking(&g_tex, &g_tgt, &seed_tf, &cfg, AlignmentSchedule::CoarseThenFine)
            .map_err(|e| match e {
                MotionVulkanError::Align(f) => f,
                other => panic!("ожидался ImageFailure, а не {other}"),
            });
        let ans = est.resolve_with_prepared_seed(
            &make_stamp(1_000_000_000, 1),
            &make_stamp(1_016_666_667, 1),
            &gyro,
            sharp_seed,
            Some(gpu_fit),
        );
        let motion = match ans {
            MotionAnswer::Ready(m) => m,
            other => panic!("ждали Ready на резком кадре, получили {other:?}"),
        };
        let err = (motion.transform.displacement_at(BufferPoint::new(512.0, 384.0)).0
            - seed_tf.displacement_at(BufferPoint::new(512.0, 384.0)).0
            - 1.25)
            .abs();
        assert!(err < 0.25, "сведение GPU после гироскопа: ошибка {err}");
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");
}
