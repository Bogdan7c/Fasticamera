use std::sync::{Arc, Mutex};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, RawFramePassport, StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::lens_shading::{LensShadingCalibrationState, NotCalibratedReason, ValidAreaOnSensor};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop, ZoomFactor};
use camera_motion::{
    CameraMotionEntry, FrameMotion, ImageCheck, MOTION_PROFILE_SCHEMA, MotionProvenance, OpticalStabilization,
    ProfileFacing,
};
use frame_journal::record::AlignmentFate;
use isp_vulkan::viewfinder::PreviewResolutionPolicy;
use motion_vulkan::{InlineAlignDiagnostics, InlineAlignModel, InlineAlignStatus};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySubscription;
use shell_contract::motion::{AngularVelocity, GyroSample, MotionRing, OrientationSubscription, SensorSourceError};

use super::*;

fn motion_with(transform: TargetToReference, error_px: f64) -> MotionAnswer {
    MotionAnswer::Ready(FrameMotion {
        transform,
        provenance: MotionProvenance::GyroRefinedByImage,
        expected_error: PixelDistance(error_px),
        image: ImageCheck::NotProvided,
        gyro_disagreement: None,
    })
}

#[test]
fn unavailable_motion_stays_unavailable_and_never_becomes_identity() {
    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };
    let aligned = transform_sensor_to_preview(
        &MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
            gyro: camera_motion::GyroUnavailable::NoSamples,
            image: camera_motion::ImageVerdict::NotProvided,
        }),
        valid,
        None,
    );
    assert!(matches!(
        aligned,
        FrameAlignment::Unavailable(NoMotionReason::NoEvidence { .. })
    ));
}

#[test]
fn full_sensor_conjugation_translates_origin_and_keeps_error_scale() {
    let valid = PixelRect {
        left: 16,
        top: 384,
        size: PixelSize::new(4064, 2304),
    };
    // В буфере: сдвиг (4, -2). На плоскости FullSensor сдвиг тот же (4, -2).
    let ans = motion_with(TargetToReference::translation(4.0, -2.0), 0.25);
    let FrameAlignment::Aligned {
        transform,
        expected_error,
    } = transform_sensor_to_preview(&ans, valid, None)
    else {
        panic!("ожидался Aligned");
    };
    assert!((expected_error.pixels() - 0.25).abs() < 1e-9);
    let mapped = transform.map(denoise_model::PlanePoint { x: 100.5, y: 200.5 }).unwrap();
    assert!((mapped.x - 104.5).abs() < 1e-6);
    assert!((mapped.y - 198.5).abs() < 1e-6);
}

#[test]
fn screen_size_area_box_and_native_1x1_conjugate_scale_crop_and_error() {
    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };
    // AreaBox ~ 1080×1440 (2.84 отсчёта на ячейку -> scale ~ 1.422).
    let plan_area = PreviewGridPlan::resolve(
        valid,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: ash::vk::Extent2D {
                width: 1080,
                height: 1440,
            },
        },
    )
    .unwrap();
    let sx = plan_area.sensor_px_per_preview_cell.0 * 0.5;
    let sy = plan_area.sensor_px_per_preview_cell.1 * 0.5;
    let ans = motion_with(TargetToReference::translation(14.22, -7.11), 0.56);
    let FrameAlignment::Aligned {
        transform,
        expected_error,
    } = transform_sensor_to_preview(&ans, valid, Some(&plan_area))
    else {
        panic!("ожидался Aligned");
    };
    let mapped = transform.map(denoise_model::PlanePoint { x: 10.0, y: 20.0 }).unwrap();
    assert!((mapped.x - (10.0 + 14.22 / sx)).abs() < 1e-6);
    assert!((mapped.y - (20.0 - 7.11 / sy)).abs() < 1e-6);
    assert!((expected_error.pixels() - 0.56 / sx.min(sy)).abs() < 1e-6);

    // Зум > threshold (переход в Native1x1 со смещённым crop): проверяем поворот вокруг центра кропа.
    let zoomed_crop = ViewfinderCrop {
        aspect: CropAspect::SensorNative,
        zoom: ZoomFactor::new(4.0).unwrap(),
        center: camera_contract::viewfinder_crop::CropCenter::ValidAreaCenter,
    };
    let plan_1x1 = PreviewGridPlan::resolve(
        valid,
        &zoomed_crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: ash::vk::Extent2D {
                width: 1080,
                height: 1440,
            },
        },
    )
    .unwrap();
    assert!(matches!(
        plan_1x1.sampling,
        isp_vulkan::viewfinder::PreviewSamplingMode::Native1x1
    ));
    // Поворот на 90° вокруг (source_crop.left + 100, source_crop.top + 50): в плоскости это (100, 50) неподвижная точка!
    let cx = f64::from(plan_1x1.source_crop.left) + 100.0;
    let cy = f64::from(plan_1x1.source_crop.top) + 50.0;
    let rot = TargetToReference {
        matrix: [[0.0, -1.0, cx + cy], [1.0, 0.0, cy - cx], [0.0, 0.0, 1.0]],
    };
    let FrameAlignment::Aligned {
        transform: rot_plane, ..
    } = transform_sensor_to_preview(&motion_with(rot, 0.1), valid, Some(&plan_1x1))
    else {
        panic!("ожидался Aligned");
    };
    let fixed = rot_plane.map(denoise_model::PlanePoint { x: 100.0, y: 50.0 }).unwrap();
    assert!((fixed.x - 100.0).abs() < 1e-6);
    assert!((fixed.y - 50.0).abs() < 1e-6);
}

#[test]
fn recover_sensor_transform_inverts_preview_mapping_and_anchor_origin_shift() {
    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };
    let screen = PreviewResolutionPolicy::ScreenSize {
        display_logical: ash::vk::Extent2D {
            width: 1080,
            height: 1440,
        },
    };
    let plan_area = PreviewGridPlan::resolve(
        valid,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        screen,
    )
    .expect("plan AreaBox");
    let zoomed_crop = ViewfinderCrop {
        aspect: CropAspect::SensorNative,
        zoom: ZoomFactor::new(4.0).expect("zoom"),
        center: camera_contract::viewfinder_crop::CropCenter::ValidAreaCenter,
    };
    let plan_1x1 =
        PreviewGridPlan::resolve(valid, &zoomed_crop, SensorOrientation::Degrees90, screen).expect("plan Native1x1");
    assert!(plan_1x1.source_crop.left > 0 && plan_1x1.source_crop.top > 0);

    let sensor_truth = TargetToReference {
        matrix: [[0.9998, -0.015, 21.5], [0.014, 1.0001, -13.25], [1.2e-6, -9e-7, 1.0]],
    };
    for (plan, anchor_origin) in [(&plan_area, [5, -3]), (&plan_1x1, [-7, 4])] {
        let mapping = preview_mapping(valid, Some(plan));
        let (sx, sy, ox, oy) = mapping;
        let h_preview = conjugate_sensor_to_preview(&sensor_truth, sx, sy, ox, oy);
        let shift_x = 2.0 * f64::from(anchor_origin[0]);
        let shift_y = 2.0 * f64::from(anchor_origin[1]);
        let r2 = h_preview.matrix[2];
        let shader_f2a = [
            [
                h_preview.matrix[0][0] - shift_x * r2[0],
                h_preview.matrix[0][1] - shift_x * r2[1],
                h_preview.matrix[0][2] - shift_x * r2[2],
            ],
            [
                h_preview.matrix[1][0] - shift_y * r2[0],
                h_preview.matrix[1][1] - shift_y * r2[1],
                h_preview.matrix[1][2] - shift_y * r2[2],
            ],
            r2,
        ];
        let recovered = recover_sensor_transform_from_gpu_fit(shader_f2a, anchor_origin, mapping)
            .expect("матрица должна восстановиться");
        let pt = camera_motion::units::BufferPoint::new(2048.0, 1536.0);
        let (p_rec, p_exp) = (recovered.map(pt), sensor_truth.map(pt));
        assert!(
            (p_rec.x - p_exp.x).abs() < 1e-6 && (p_rec.y - p_exp.y).abs() < 1e-6,
            "{p_rec:?} vs {p_exp:?}"
        );
    }

    let singular = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0]];
    assert!(recover_sensor_transform_from_gpu_fit(singular, [0, 0], (1.0, 1.0, 0.0, 0.0)).is_none());
    let non_finite = [[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    assert!(recover_sensor_transform_from_gpu_fit(non_finite, [0, 0], (1.0, 1.0, 0.0, 0.0)).is_none());
}

struct RetentionRingMotionSource {
    rings: Mutex<Vec<Arc<MotionRing>>>,
}

impl RetentionRingMotionSource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            rings: Mutex::new(Vec::new()),
        })
    }

    fn ring(&self) -> Arc<MotionRing> {
        Arc::clone(self.rings.lock().expect("замок").last().expect("подписка создана"))
    }
}

impl MotionSource for RetentionRingMotionSource {
    fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        let ring = Arc::new(MotionRing::new(request.ring_capacity()));
        self.rings.lock().expect("замок").push(Arc::clone(&ring));
        Ok(GyroSubscription::new(ring, Box::new(())))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent {
            sensor: "accelerometer",
        })
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "gravity" })
    }
}

fn test_stream_passport() -> Arc<StreamPassport> {
    let size = PixelSize::new(4096, 3072);
    Arc::new(StreamPassport {
        camera: CameraId::new("2").expect("id"),
        raw_format: RawFormat::Raw16,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(size),
        lens_shading: LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    })
}

fn test_motion_profile() -> Arc<DeviceMotionProfile> {
    Arc::new(DeviceMotionProfile {
        schema: MOTION_PROFILE_SCHEMA.to_owned(),
        device: "Test".to_owned(),
        cameras: vec![CameraMotionEntry {
            camera: "2".to_owned(),
            facing: ProfileFacing::Back,
            focal_px: 1000.0,
            principal_point_px: [2048.0, 1536.0],
            stabilization: OpticalStabilization::Absent,
            clock_offset_ns: 0,
            source: "test".to_owned(),
        }],
    })
}

fn test_passport(stream: &Arc<StreamPassport>, seq: u64, ts_ns: i64) -> RawFramePassport {
    RawFramePassport {
        stream: Arc::clone(stream),
        sequence: FrameSequence(seq),
        sensor_timestamp: SensorTimestamp::from_nanos(ts_ns),
        capture: FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(seq as i64),
                sensor_timestamp: Some(SensorTimestamp::from_nanos(ts_ns)),
                exposure_time: Some(Duration::from_millis(8)),
                sensitivity_iso: Some(100),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(Duration::from_millis(10)),
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
            },
            color: CaptureColorHints {
                dynamic_black_level: None,
                dynamic_white_level: None,
                color_gains: None,
                neutral_color_point: None,
                noise_profile: None,
            },
        }),
    }
}

#[test]
fn long_stream_past_five_second_gyro_retention_stays_aligned_without_restarts() {
    let Some(context) = super::super::screen_tests::context_or_skip() else {
        return;
    };
    let source = RetentionRingMotionSource::new();
    let motion_src: Arc<dyn MotionSource> = source.clone();
    let mut bridge = MotionBridge::new(&context, 3, Some(test_motion_profile()), Some(motion_src));
    bridge.sync_mode(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroOnly,
    );
    let ring = source.ring();
    let stream = test_stream_passport();

    let push_gyro = |from_ns: i64, to_ns: i64, yaw: f32| {
        let mut t = from_ns;
        while t <= to_ns {
            let _ = ring.push(GyroSample {
                time: BoottimeNanos::from_nanos(t),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.0,
                    y_rad_per_s: yaw,
                    z_rad_per_s: 0.0,
                },
            });
            t += 2_500_000;
        }
    };

    // Часть 1: 10 секунд (600 кадров @ 60 к/с) при 5-секундном кольце — ни одного срыва после 5 с.
    let base_ns: i64 = 1_000_000_000;
    let step_ns: i64 = 16_666_667;
    let mut pushed_up_to = base_ns - 62_500_000;
    push_gyro(pushed_up_to, base_ns + 60_000_000, 0.0);
    pushed_up_to = base_ns + 60_000_000;

    let p0 = test_passport(&stream, 0, base_ns);
    let prep0 = bridge.prepare_alignment(
        &p0,
        StreamGeneration(1),
        None,
        ViewfinderDenoiseAlignment::GyroOnly,
        0.6,
    );
    assert!(matches!(prep0.alignment, FrameAlignment::Unavailable(_)));
    bridge.commit_after_submit(true, false, false, prep0.target_stamp, prep0.sensor_to_anchor);

    for k in 1_u64..=600 {
        let ts = base_ns + (k as i64) * step_ns;
        push_gyro(pushed_up_to + 2_500_000, ts + 60_000_000, 0.0);
        pushed_up_to = ts + 60_000_000;
        let pk = test_passport(&stream, k, ts);
        let prep = bridge.prepare_alignment(
            &pk,
            StreamGeneration(1),
            None,
            ViewfinderDenoiseAlignment::GyroOnly,
            0.6,
        );
        assert!(
            matches!(prep.alignment, FrameAlignment::Aligned { .. }),
            "кадр {k} не должен срываться: {:?}",
            prep.alignment
        );
        bridge.commit_after_submit(false, false, false, prep.target_stamp, prep.sensor_to_anchor);
    }
    assert!(ring.stats().evicted > 0, "якорь обязан был вытесниться из 5с кольца");

    // Часть 2: постоянный дрейф МЭМС-гироскопа 0.002 рад/с за 10 с (=20 px без коррекции), но
    // периодическое GPU-подтверждение identity держит уход < 1 px.
    bridge.invalidate_anchor();
    let bias_base = ts_after(base_ns, 650, step_ns);
    push_gyro(
        pushed_up_to.max(bias_base - 62_500_000) + 2_500_000,
        bias_base + 60_000_000,
        0.002,
    );
    pushed_up_to = (pushed_up_to.max(bias_base - 62_500_000) + 2_500_000).max(bias_base + 60_000_000);
    let pb0 = test_passport(&stream, 1000, bias_base);
    let preb0 = bridge.prepare_alignment(
        &pb0,
        StreamGeneration(2),
        None,
        ViewfinderDenoiseAlignment::GyroOnly,
        0.6,
    );
    bridge.commit_after_submit(true, false, false, preb0.target_stamp, preb0.sensor_to_anchor);

    let mut stamps: Vec<FrameStamp> = Vec::with_capacity(601);
    let identity_f2a = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for k in 1_u64..=600 {
        let ts = bias_base + (k as i64) * step_ns;
        push_gyro(pushed_up_to + 2_500_000, ts + 60_000_000, 0.002);
        pushed_up_to = ts + 60_000_000;
        let pk = test_passport(&stream, 1000 + k, ts);
        let prep = bridge.prepare_alignment(
            &pk,
            StreamGeneration(2),
            None,
            ViewfinderDenoiseAlignment::GyroOnly,
            0.6,
        );
        let FrameAlignment::Aligned { transform, .. } = prep.alignment else {
            panic!("кадр {k} сорвался");
        };
        if k == 600 {
            let mapped = transform
                .map(denoise_model::PlanePoint { x: 2048.0, y: 1536.0 })
                .expect("map");
            let disp = ((mapped.x - 2048.0).powi(2) + (mapped.y - 1536.0).powi(2)).sqrt();
            assert!(disp < 1.0, "дрейф гироскопа не снят GPU-подтверждением: disp={disp} px");
        }
        stamps.push(prep.target_stamp.clone().expect("stamp"));
        bridge.commit_after_submit(false, false, false, prep.target_stamp, prep.sensor_to_anchor);
        if k >= 2 {
            let meta = SlotAlignMeta {
                anchor_generation: bridge.anchor_generation,
                keyframe_generation: bridge.keyframe_generation,
                stamp: stamps[(k - 2) as usize].clone(),
                mapping: (1.0, 1.0, 0.0, 0.0),
                anchor_origin_cells: [0, 0],
            };
            bridge.apply_confirmed_gpu_fit(&meta, identity_f2a);
        }
    }
}

#[test]
fn sliding_keyframe_promotion_resets_gyro_base_keeps_anchor_gen_and_filters_stale_fit() {
    let Some(context) = super::super::screen_tests::context_or_skip() else {
        return;
    };
    let source = RetentionRingMotionSource::new();
    let motion_src: Arc<dyn MotionSource> = source.clone();
    let mut bridge = MotionBridge::new(&context, 3, Some(test_motion_profile()), Some(motion_src));
    bridge.enable_sliding_keyframe();
    bridge.sync_mode(
        ViewfinderDenoiseMode::Bilateral5x5,
        ViewfinderDenoiseAlignment::GyroAndImage,
    );
    let ring = source.ring();
    let stream = test_stream_passport();
    let base_ns: i64 = 2_000_000_000;
    let step_ns: i64 = 33_333_333;
    for t in (base_ns - 60_000_000..=base_ns + 200_000_000).step_by(2_500_000) {
        let _ = ring.push(GyroSample {
            time: BoottimeNanos::from_nanos(t),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        });
    }

    // Холодный старт -> опора.
    let p0 = test_passport(&stream, 0, base_ns);
    let prep0 = bridge.prepare_alignment(
        &p0,
        StreamGeneration(1),
        None,
        ViewfinderDenoiseAlignment::GyroAndImage,
        0.6,
    );
    bridge.commit_after_submit(true, true, false, prep0.target_stamp, prep0.sensor_to_anchor);
    let anc_gen0 = bridge.anchor_generation;
    let kf_gen0 = bridge.keyframe_generation;

    // Промоушен ключевого кадра на следующем кадре (promoted_keyframe = true):
    // `anchor_generation` сохраняется (для FallbackReset), `keyframe_generation` растёт, база -> IDENTITY.
    let p1 = test_passport(&stream, 1, base_ns + step_ns);
    let s1 = frame_stamp_of(&p1, StreamGeneration(1)).unwrap();
    bridge.commit_after_submit(
        false,
        false,
        true,
        Some(s1.clone()),
        Some(TargetToReference::translation(50.0, 0.0)),
    );
    assert_eq!(bridge.anchor_generation, anc_gen0);
    assert_eq!(bridge.keyframe_generation, kf_gen0 + 1);
    assert_eq!(bridge.frames_since_keyframe, 0);
    let cb = bridge.confirmed_base.as_ref().expect("confirmed_base");
    assert_eq!(cb.to_anchor, TargetToReference::IDENTITY);

    // Запоздавший GPU-ответ с предыдущим `keyframe_generation` не должен затирать новый `IDENTITY`.
    let stale_meta = SlotAlignMeta {
        anchor_generation: anc_gen0,
        keyframe_generation: kf_gen0,
        stamp: frame_stamp_of(&test_passport(&stream, 2, base_ns + 2 * step_ns), StreamGeneration(1)).unwrap(),
        mapping: (1.0, 1.0, 0.0, 0.0),
        anchor_origin_cells: [0, 0],
    };
    let mut late = solver_verdict(InlineAlignStatus::AppliedImageFit);
    late.frame_to_anchor = [[1.0, 0.0, 99.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    assert_eq!(
        bridge.apply_verdict(Some(late), Some(stale_meta), &[0_u64; 0]),
        AlignmentFate::StaleKeyframe
    );
    assert_eq!(
        bridge.confirmed_base.as_ref().unwrap().to_anchor,
        TargetToReference::IDENTITY
    );

    // Заодно проверяем `exposure_product_of`: валидная пара (8 мс * ISO 100 = 0.8) и Missing -> 0.0.
    assert!((sliding::exposure_product_of(&p1) - 0.8).abs() < 1e-4);
    let mut missing = p1;
    missing.capture = FrameCaptureMeta::Missing {
        reason: camera_contract::frame_passport::MissingCaptureMeta::PairingTimedOut,
    };
    assert_eq!(sliding::exposure_product_of(&missing), 0.0);
}

/// Вердикт решателя с заданным статусом; числа — правдоподобные, на решение моста влияет только статус.
fn solver_verdict(status: InlineAlignStatus) -> InlineAlignDiagnostics {
    InlineAlignDiagnostics {
        status,
        model: InlineAlignModel::None,
        usable_tiles: 40,
        inlier_tiles: 3,
        attempted_tiles: 48,
        required_inliers: 12,
        residual_px: 0.0,
        expected_error_px: 0.0,
        model_f_test: None,
        frame_to_anchor: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        did_soft_rebase: false,
        did_promote_kf: false,
    }
}

#[test]
fn a_verdict_for_a_dropped_anchor_is_named_stale_and_resets_nothing() {
    let Some(context) = super::super::screen_tests::context_or_skip() else {
        return;
    };
    let mut bridge = MotionBridge::new(&context, 3, Some(test_motion_profile()), None);
    let stream = test_stream_passport();
    let meta_of = |bridge: &MotionBridge| SlotAlignMeta {
        anchor_generation: bridge.anchor_generation,
        keyframe_generation: bridge.keyframe_generation,
        stamp: frame_stamp_of(&test_passport(&stream, 1, 1_000_000_000), StreamGeneration(1)).unwrap(),
        mapping: (1.0, 1.0, 0.0, 0.0),
        anchor_origin_cells: [0, 0],
    };
    let judged_before_the_drop = meta_of(&bridge);
    bridge.invalidate_anchor();
    let generation = bridge.anchor_generation;
    let reset = solver_verdict(InlineAlignStatus::FallbackReset);

    // Опора под вердиктом снята: сброс, который он просит, уже не выполняется — ни с данными слота, ни без них.
    assert_eq!(
        bridge.apply_verdict(Some(reset), Some(judged_before_the_drop), &[0_u64; 0]),
        AlignmentFate::Stale
    );
    assert_eq!(
        bridge.apply_verdict(Some(reset), None, &[0_u64; 0]),
        AlignmentFate::Stale
    );
    assert_eq!(
        bridge.anchor_generation, generation,
        "устаревший вердикт опору не трогает"
    );

    assert_eq!(bridge.apply_verdict(None, None, &[0_u64; 0]), AlignmentFate::Absent);
    let current = meta_of(&bridge);
    assert_eq!(
        bridge.apply_verdict(
            Some(solver_verdict(InlineAlignStatus::FallbackGyro)),
            Some(current.clone()),
            &[0_u64; 0]
        ),
        AlignmentFate::GyroOnly
    );
    assert_eq!(
        bridge.apply_verdict(Some(reset), Some(current), &[0_u64; 0]),
        AlignmentFate::AnchorReset
    );
    assert_eq!(bridge.anchor_generation, generation + 1, "сброс выполнен: опора снята");
}

fn ts_after(base: i64, k: i64, step: i64) -> i64 {
    base + k * step
}

// Тесты журнальных фактов моста (flight-recorder 04): отдельный файл, чтобы этот не рос.
#[path = "motion_bridge_journal_tests.rs"]
mod journal_tests;
