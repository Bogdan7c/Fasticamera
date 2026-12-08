//! Прогон стабилизатора по настоящему формату серий `raw-series` (`SeriesWriter` / `SeriesReader`)
//! и реальному профилю `device-profiles/oneplus-cph2447/camera-motion.json`:
//! * автономные тесты (всегда запускаются в CI): запись серий `walk`, `pan_slow`, `pan_fast`
//!   через `SeriesWriter`, чтение через `SeriesReader`, проверка снижения RMS-дрожи,
//!   отсутствия перехлёста и строгого соблюдения `0` чёрных пикселей;
//! * прогон по реальным записанным сериям OnePlus 11 (`20261130-114732_cam2`, `114841_cam2`,
//!   `114921_cam2`, `114952_cam3`, `115012_cam3`, `115029_cam3`), если на хосте передан путь
//!   `FASTICAMERA_RAW_SERIES_DIR`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "интеграционные тесты")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::lens_shading::{LensShadingCalibrationState, NotCalibratedReason, ValidAreaOnSensor};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use camera_motion::{
    CameraGeometry, DeviceMotionProfile, FrameTiming, OpticalStabilization, PassportTimingFields, StreamEpoch,
    StreamGeometryFacts, StreamKey,
};
use raw_series::{
    BufferLayout, CameraLostFrames, ClosingFacts, EnvironmentFacts, FrameHeader, GyroPolicy, RecordingEnvironment,
    RegionRequest, RequestedSeries, SeriesId, SeriesLength, SeriesOrigin, SeriesReader, SeriesStamp, SeriesStart,
    SeriesTermination, SeriesWriter, ThermalFacts,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};
use video_contract::{PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings};
use video_stabilization::rotation::UnitQuat;
use video_stabilization::{
    FrameStabilizationInput, OisCompensationMode, RadialDistortion, StabilizedFrame, StabilizerConfig,
    StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

const PROFILE_JSON: &str = include_str!("../../../device-profiles/oneplus-cph2447/camera-motion.json");
const FRAME_INTERVAL_NS: i64 = 16_666_667;

struct TempSeriesDir(PathBuf);

impl TempSeriesDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("video-stab-series-{}-{label}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    fn series_path(&self) -> PathBuf {
        self.0.join("series")
    }
}

impl Drop for TempSeriesDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Итоговая статистика прогона одной серии через `VideoStabilizer`.
#[derive(Debug, Clone)]
struct ReplayStats {
    frames_processed: usize,
    frames_degraded: usize,
    black_pixel_violations: usize,
    boundary_clamped_frames: usize,
    max_auto_zoom: f32,
    raw_rms_step_deg: f64,
    stab_rms_step_deg: f64,
}

fn build_geometry_from_profile(stream: &StreamPassport) -> CameraGeometry {
    let profile = DeviceMotionProfile::parse(PROFILE_JSON).expect("профиль CPH2447");
    let facts = StreamGeometryFacts {
        sensor_orientation: stream.sensor_orientation,
        valid_area: stream.valid_area,
        sensor_area: stream.sensor_area,
    };
    profile
        .geometry_for(stream.camera.as_str(), &facts)
        .expect("камера в профиле")
}

fn replay_open_series(
    dir: &Path,
    settings: StabilizationSettings,
    ois_override: Option<OisCompensationMode>,
) -> ReplayStats {
    let mut reader = SeriesReader::open(dir).expect("SeriesReader::open");
    let manifest = reader.manifest().clone();
    let written = reader.written_frames().to_vec();
    assert!(!written.is_empty(), "серия пуста: {}", dir.display());

    let stream_passport = manifest.stream.into_passport().expect("StreamPassport из манифеста");
    let geom = build_geometry_from_profile(&stream_passport);
    let ois_mode = ois_override.unwrap_or(match geom.stabilization() {
        OpticalStabilization::Absent => OisCompensationMode::PureGyro,
        OpticalStabilization::ActiveUnreported => OisCompensationMode::HybridWithOis,
    });
    let distortion = if stream_passport.camera.as_str() == "3" {
        RadialDistortion::ONEPLUS11_ULTRAWIDE_ESTIMATE
    } else {
        RadialDistortion::None
    };

    let cfg = StabilizerConfig::new(StabilizerConfigSpec {
        settings,
        look_ahead_frames: 5,
        ois_mode,
        distortion,
        ..StabilizerConfigSpec::default()
    })
    .expect("cfg");
    let mut stab = VideoStabilizer::new(cfg);

    let t_first = written.first().expect("first").sensor_timestamp.as_nanos();
    let t_last = written.last().expect("last").sensor_timestamp.as_nanos();
    let gyro_slice = reader
        .gyro_between(
            BoottimeNanos::from_nanos(t_first - 80_000_000),
            BoottimeNanos::from_nanos(t_last + 80_000_000),
            GyroPolicy {
                max_gap: Duration::from_millis(25),
            },
        )
        .expect("gyro_between");
    stab.ingest_gyro_samples(&gyro_slice.samples);

    let s_key = StreamKey {
        camera: stream_passport.camera.clone(),
        epoch: StreamEpoch(1),
    };
    let out_size = PixelSize::new(3840, 2160);
    let rows = stream_passport.valid_area.size.height;
    let mut ready_frames: Vec<(StabilizedFrame, FrameTiming)> = Vec::new();
    let mut timings = Vec::new();
    let mut frames_degraded = 0usize;

    for w in &written {
        let (exposure, readout_skew) = match &w.capture {
            FrameCaptureMeta::Paired(details) => (
                details.result.exposure_time.unwrap_or_else(|| Duration::from_millis(8)),
                details
                    .result
                    .rolling_shutter_skew
                    .unwrap_or_else(|| Duration::from_micros(16_000)),
            ),
            FrameCaptureMeta::Missing { .. } => (Duration::from_millis(8), Duration::from_micros(16_000)),
        };
        let timing = FrameTiming::from_passport(PassportTimingFields {
            exposure_start: w.sensor_timestamp,
            exposure: Some(exposure),
            readout_skew: Some(readout_skew),
            rows,
        })
        .expect("timing");
        timings.push(timing);

        let res = stab.push_frame(
            FrameStabilizationInput {
                frame_id: w.index.0,
                stream: s_key.clone(),
                geometry: geom,
                valid_area: stream_passport.valid_area,
                output_extent: out_size,
                timing,
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            None,
        );
        match res {
            StabilizerOutput::Buffering { .. } => {}
            StabilizerOutput::Ready(f) => {
                let idx = f.frame_id as usize;
                ready_frames.push((f, timings[idx]));
            }
            StabilizerOutput::Passthrough(f) => {
                let idx = f.frame_id as usize;
                ready_frames.push((f, timings[idx]));
            }
            StabilizerOutput::Degraded { frame, .. } => {
                frames_degraded += 1;
                let idx = frame.frame_id as usize;
                ready_frames.push((frame, timings[idx]));
            }
        }
    }
    for out in stab.flush() {
        match out {
            StabilizerOutput::Ready(f) | StabilizerOutput::Passthrough(f) => {
                let idx = f.frame_id as usize;
                ready_frames.push((f, timings[idx]));
            }
            StabilizerOutput::Degraded { frame, .. } => {
                frames_degraded += 1;
                let idx = frame.frame_id as usize;
                ready_frames.push((frame, timings[idx]));
            }
            StabilizerOutput::Buffering { .. } => {}
        }
    }

    let mut black_pixel_violations = 0usize;
    let mut boundary_clamped_frames = 0usize;
    let mut max_auto_zoom = 1.0_f32;

    // Считаем меж-кадровую RMS угловой тряски сырого потока против стабилизированного.
    let mut integrator = video_stabilization::GyroStreamIntegrator::default();
    integrator.ingest_samples(&gyro_slice.samples);
    let mut world_pose_raw = UnitQuat::IDENTITY;
    let mut prev_center_ns: Option<f64> = None;
    let mut raw_dirs = Vec::with_capacity(ready_frames.len());
    let mut stab_dirs = Vec::with_capacity(ready_frames.len());

    let pp = geom.principal_point();
    let f_px = geom.focal_px();
    let axes = geom.gyro_axes();

    for (frame, timing) in &ready_frames {
        if !frame.warp_grid.all_vertices_within_unit_bounds() {
            black_pixel_violations += 1;
        }
        if frame.warp_grid.is_boundary_clamped() {
            boundary_clamped_frames += 1;
        }
        max_auto_zoom = max_auto_zoom.max(frame.warp_grid.applied_auto_zoom());

        let c_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
        if let Some(prev) = prev_center_ns {
            let dq = integrator.device_rotation_between(prev, c_ns);
            world_pose_raw = world_pose_raw.then(dq);
        }
        prev_center_ns = Some(c_ns);

        let q_cam = video_stabilization::device_quat_to_camera(world_pose_raw, axes);
        raw_dirs.push(q_cam.rotate_vec([0.0, 0.0, 1.0]));

        let pt = frame.warp_grid.map_output_uv_to_buffer_px(0.5, 0.5);
        let d_virt_cam = [(pt.x - pp.x) / f_px, (pt.y - pp.y) / f_px, 1.0];
        let (xn, yn) = distortion.undistort_normalized(d_virt_cam[0], d_virt_cam[1]);
        stab_dirs.push(q_cam.rotate_vec([xn, yn, 1.0]));
    }

    // Оцениваем RMS второй разности по установившимся кадрам `5..len-5` (где работает полное окно look-ahead).
    let steady_raw = &raw_dirs[5..raw_dirs.len().saturating_sub(5)];
    let steady_stab = &stab_dirs[5..stab_dirs.len().saturating_sub(5)];

    let rms_second_diff_deg = |dirs: &[[f64; 3]]| -> f64 {
        if dirs.len() < 3 {
            return 0.0;
        }
        // Вторая разность угла между соседними направлениями: не зависит от постоянной панорамы,
        // измеряет именно ВЧ-тряску/рывки (jitter)!
        let angle_between = |a: [f64; 3], b: [f64; 3]| -> [f64; 2] {
            let na = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-9);
            let nb = (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt().max(1e-9);
            [(b[0] / nb - a[0] / na), (b[1] / nb - a[1] / na)]
        };
        let mut sum_sq = 0.0;
        let mut cnt = 0usize;
        for w in dirs.windows(3) {
            let d1 = angle_between(w[0], w[1]);
            let d2 = angle_between(w[1], w[2]);
            let accel = (d2[0] - d1[0]).hypot(d2[1] - d1[1]).to_degrees();
            sum_sq += accel * accel;
            cnt += 1;
        }
        (sum_sq / (cnt.max(1) as f64)).sqrt()
    };

    ReplayStats {
        frames_processed: ready_frames.len(),
        frames_degraded,
        black_pixel_violations,
        boundary_clamped_frames,
        max_auto_zoom,
        raw_rms_step_deg: rms_second_diff_deg(steady_raw),
        stab_rms_step_deg: rms_second_diff_deg(steady_stab),
    }
}

fn write_synthetic_series(dir: &Path, camera_id_str: &str, frame_count: u64, kind: &str) {
    let (w, h, stride, skew_us) = match camera_id_str {
        "3" => (4000_u32, 3000_u32, 5000_u32, 16_280_u64),
        _ => (4096_u32, 3072_u32, 5120_u32, 13_660_u64),
    };
    let small_w = 16_u32;
    let small_h = 4_u32;
    let valid_size = PixelSize::new(w, h);

    let stream = Arc::new(StreamPassport {
        camera: CameraId::new(camera_id_str).expect("cam"),
        raw_format: RawFormat::Raw10,
        buffer_size: valid_size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: valid_size,
        },
        sensor_area: ValidAreaOnSensor::whole_active_array(valid_size),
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
        lens_shading: LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera),
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    });

    let start_ts = 10_000_000_000_i64;
    let start = SeriesStart {
        series_id: SeriesId(format!("synth-{kind}-{camera_id_str}")),
        origin: SeriesOrigin::Scenario { name: kind.to_owned() },
        requested: RequestedSeries {
            length: SeriesLength::Frames {
                count: u32::try_from(frame_count).unwrap_or(60),
            },
            regions: vec![RegionRequest::crop(
                "tiny",
                PixelRect {
                    left: 0,
                    top: 0,
                    size: PixelSize::new(small_w, small_h),
                },
            )],
        },
        environment: RecordingEnvironment {
            app_build: "test".to_owned(),
            device: "OnePlus CPH2447".to_owned(),
        },
        stream,
        buffer: BufferLayout {
            format: RawFormat::Raw10,
            width: valid_size.width,
            height: valid_size.height,
            row_stride_bytes: stride,
            buffer_bytes: u64::from(stride) * u64::from(valid_size.height),
        },
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(start_ts - 50_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: EnvironmentFacts {
            thermal: Some(ThermalFacts {
                status: "none".to_owned(),
                headroom: Some(0.8),
            }),
            free_space_bytes: Some(10_000_000_000),
        },
    };

    let mut writer = SeriesWriter::create(dir, start).expect("SeriesWriter");
    let frame_buf = vec![0x55_u8; (u64::from(stride) * u64::from(valid_size.height)) as usize];
    for seq in 0..frame_count {
        let ts = SensorTimestamp::from_nanos(start_ts + (seq as i64) * FRAME_INTERVAL_NS);
        writer
            .write_frame(
                FrameHeader {
                    sequence: FrameSequence(seq),
                    sensor_timestamp: ts,
                    capture: FrameCaptureMeta::Paired(FrameCaptureDetails {
                        result: CaptureResultMeta {
                            frame_number: FrameNumber(seq as i64),
                            sensor_timestamp: Some(ts),
                            exposure_time: Some(Duration::from_millis(8)),
                            sensitivity_iso: Some(200),
                            reported_frame_duration: None,
                            rolling_shutter_skew: Some(Duration::from_micros(skew_us)),
                            three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
                        },
                        color: CaptureColorHints::default(),
                    }),
                },
                &frame_buf,
            )
            .expect("write frame");
    }

    let total_ns = (frame_count as i64) * FRAME_INTERVAL_NS + 120_000_000;
    let mut gyro = Vec::new();
    let mut t_ns = start_ts - 100_000_000;
    while t_ns <= start_ts + total_ns {
        let t_s = ((t_ns - start_ts) as f64) / 1e9;
        let (wx, wy, wz) = match kind {
            "walk" => (
                0.08 * (2.0 * std::f64::consts::PI * 2.1 * t_s).sin()
                    + 0.05 * (2.0 * std::f64::consts::PI * 5.8 * t_s).cos(),
                0.10 * (2.0 * std::f64::consts::PI * 1.9 * t_s).cos()
                    + 0.04 * (2.0 * std::f64::consts::PI * 7.2 * t_s).sin(),
                0.04 * (2.0 * std::f64::consts::PI * 2.0 * t_s).sin(),
            ),
            "pan_slow" => (
                0.02 * (2.0 * std::f64::consts::PI * 4.5 * t_s).sin(),
                0.35 + 0.02 * (2.0 * std::f64::consts::PI * 5.0 * t_s).cos(),
                0.0,
            ),
            "pan_fast" => (
                0.03 * (2.0 * std::f64::consts::PI * 5.0 * t_s).sin(),
                if (0.25..=0.65).contains(&t_s) { 1.65 } else { 0.0 },
                0.0,
            ),
            _ => (0.0, 0.0, 0.0),
        };
        gyro.push(GyroSample {
            time: BoottimeNanos::from_nanos(t_ns),
            velocity: AngularVelocity {
                x_rad_per_s: wx as f32,
                y_rad_per_s: wy as f32,
                z_rad_per_s: wz as f32,
            },
        });
        t_ns += 2_500_000;
    }
    writer.append_gyro(&gyro).expect("append_gyro");
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: EnvironmentFacts {
                thermal: None,
                free_space_bytes: None,
            },
            reader_pool_exhaustions: 0,
            camera_lost_frames: CameraLostFrames::Counted(0),
        })
        .expect("finish");
}

#[test]
fn raw_series_replay_walk_pan_slow_pan_fast_on_cph2447_profile() {
    for (cam, kind) in [("3", "walk"), ("3", "pan_slow"), ("2", "pan_fast")] {
        let tmp = TempSeriesDir::new(kind);
        write_synthetic_series(&tmp.series_path(), cam, 75, kind);

        let stats = replay_open_series(
            &tmp.series_path(),
            StabilizationSettings {
                mode: StabilizationMode::Action,
                sensitivity: StabilizationSensitivity::try_from(85).expect("85"),
                pan_response: PanResponseCurve::AdaptiveRelease,
            },
            Some(OisCompensationMode::PureGyro),
        );

        assert_eq!(stats.frames_processed, 75, "{kind}: потеря кадров при flush");
        assert_eq!(stats.frames_degraded, 0, "{kind}: деградация при целом гироскопе");
        assert_eq!(stats.black_pixel_violations, 0, "{kind}: чёрные пиксели запрещены");
        // В pan_fast включён AdaptiveRelease на скорости 1.65 рад/с (95°/с) — стаб осознанно
        // мягко отпускает быструю проводку вместо жёсткого упора, но всё равно гасит ~45 % рывков.
        let max_ratio = if kind == "pan_fast" { 0.65 } else { 0.50 };
        assert!(
            stats.stab_rms_step_deg < stats.raw_rms_step_deg * max_ratio,
            "{kind} (cam{cam}): RMS рывков не снижен достаточно: raw={:.4}°, stab={:.4}°",
            stats.raw_rms_step_deg,
            stats.stab_rms_step_deg
        );
    }
}

#[test]
fn optional_real_device_raw_series_replay_if_present() {
    let Ok(root) = std::env::var("FASTICAMERA_RAW_SERIES_DIR") else {
        return;
    };
    let root_path = Path::new(&root);
    let targets = [
        "20261130-114732_cam2",
        "20261130-114841_cam2",
        "20261130-114921_cam2",
        "20261130-114952_cam3",
        "20261130-115012_cam3",
        "20261130-115029_cam3",
    ];
    for id in targets {
        let dir = root_path.join(id);
        assert!(dir.exists(), "ожидалась серия {}", dir.display());
        let stats = replay_open_series(
            &dir,
            StabilizationSettings {
                mode: StabilizationMode::Action,
                sensitivity: StabilizationSensitivity::try_from(80).expect("80"),
                pan_response: PanResponseCurve::AdaptiveRelease,
            },
            None,
        );
        eprintln!(
            "REAL SERIES {id}: frames={}, degraded={}, black_violations={}, clamped={}, max_auto_zoom={:.4}, raw_jitter={:.4}°, stab_jitter={:.4}°",
            stats.frames_processed,
            stats.frames_degraded,
            stats.black_pixel_violations,
            stats.boundary_clamped_frames,
            stats.max_auto_zoom,
            stats.raw_rms_step_deg,
            stats.stab_rms_step_deg,
        );
        assert!(stats.frames_processed > 30);
        assert_eq!(stats.black_pixel_violations, 0);
        assert!(stats.stab_rms_step_deg <= stats.raw_rms_step_deg);
    }
}
