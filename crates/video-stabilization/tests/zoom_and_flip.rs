//! Интеграционные тесты цифрового зума, масштабирования фронталки и по-камерного OIS (`сессия video 08`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::{CameraId, LensFacing};
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameTiming, FrameTimingParts, GyroAxes,
    OpticalStabilization, StreamEpoch, StreamKey,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};
use video_contract::{HorizonBehavior, StabilizationMode, StabilizationSettings};
use video_stabilization::{
    FrameStabilizationInput, GridDimensions, HorizonLevelingCropPolicy, OisCompensationMode, RadialDistortion,
    StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoOrientationHint, VideoStabilizer, WarpGrid,
};

const FRAME_DT_NS: i64 = 16_666_667;

fn make_geometry(
    width: u32,
    height: u32,
    focal_px: f64,
    orientation: SensorOrientation,
    facing: LensFacing,
    stabilization: OpticalStabilization,
) -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px,
        principal_point: BufferPoint::new(f64::from(width) * 0.5, f64::from(height) * 0.5),
        gyro_axes: GyroAxes::derived(orientation, facing),
        stabilization,
        clock_offset: ClockOffset::from_nanos(3_000_000),
    })
    .expect("valid camera geometry")
}

fn feed_gentle_gyro(stab: &mut VideoStabilizer, count: usize) {
    let samples: Vec<GyroSample> = (0..count)
        .map(|i| GyroSample {
            time: BoottimeNanos::from_nanos((i as i64) * 2_500_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.04,
                y_rad_per_s: -0.02,
                z_rad_per_s: 0.015,
            },
        })
        .collect();
    stab.ingest_gyro_samples(&samples);
}

#[test]
fn from_crop_rect_handles_digital_zoom_and_front_4k_upscale() {
    let valid_4k = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };
    let out_4k = PixelSize::new(3840, 2160);

    // 2× зум со смещением центра к оптической оси.
    let crop_2x = PixelRect {
        left: 980,
        top: 900,
        size: PixelSize::new(2048, 1152),
    };
    let grid_2x = WarpGrid::from_crop_rect(
        GridDimensions::default(),
        valid_4k,
        crop_2x,
        out_4k,
        RadialDistortion::None,
    );
    assert!(grid_2x.all_vertices_within_unit_bounds());
    assert!((grid_2x.effective_crop_scale() - 2.0).abs() < 1e-3);
    let tl = grid_2x.sample_sensor_uv(0.0, 0.0);
    let br = grid_2x.sample_sensor_uv(1.0, 1.0);
    assert!((tl[0] - 980.0 / 4096.0).abs() < 1e-4);
    assert!((br[0] - (980.0 + 2048.0) / 4096.0).abs() < 1e-4);

    // 4× зум.
    let crop_4x = PixelRect {
        left: 1500,
        top: 1200,
        size: PixelSize::new(1024, 576),
    };
    let grid_4x = WarpGrid::from_crop_rect(
        GridDimensions::default(),
        valid_4k,
        crop_4x,
        out_4k,
        RadialDistortion::None,
    );
    assert!(grid_4x.all_vertices_within_unit_bounds());
    assert!((grid_4x.effective_crop_scale() - 4.0).abs() < 1e-3);

    // Фронт 2304×1728 → 4K 3840×2160 без обрезки по краям.
    let front_valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(2304, 1728),
    };
    let grid_front = WarpGrid::from_crop_rect(
        GridDimensions::default(),
        front_valid,
        front_valid,
        out_4k,
        RadialDistortion::None,
    );
    assert!(grid_front.all_vertices_within_unit_bounds());
    assert!((grid_front.sample_sensor_uv(0.5, 0.5)[0] - 0.5).abs() < 1e-4);
    assert!((grid_front.sample_sensor_uv(0.5, 0.5)[1] - 0.5).abs() < 1e-4);
}

#[test]
fn stabilized_digital_zoom_narrows_sensor_window_proportionally_without_out_of_bounds() {
    let cfg = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Action,
            ..StabilizationSettings::default()
        },
        horizon_behavior: HorizonBehavior::Disabled,
        look_ahead_frames: 2,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
        orientation_hint: VideoOrientationHint::Portrait90,
        ..StabilizerConfigSpec::default()
    })
    .expect("valid config");
    let mut stab = VideoStabilizer::new(cfg);
    feed_gentle_gyro(&mut stab, 120);

    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };
    let out_4k = PixelSize::new(3840, 2160);
    let geom = make_geometry(
        4096,
        3072,
        2865.85,
        SensorOrientation::Degrees90,
        LensFacing::Back,
        OpticalStabilization::ActiveUnreported,
    );

    let crops = [
        PixelRect {
            left: 0,
            top: 384,
            size: PixelSize::new(4096, 2304),
        }, // 1×
        PixelRect {
            left: 1000,
            top: 940,
            size: PixelSize::new(2048, 1152),
        }, // 2×
        PixelRect {
            left: 1520,
            top: 1230,
            size: PixelSize::new(1024, 576),
        }, // 4×
    ];

    let mut widths = Vec::new();
    for (idx, crop) in crops.iter().enumerate() {
        // Подаём серию кадров на каждом шаге зума, чтобы вытолкнулось из look-ahead=2.
        let mut last_grid = None;
        for step in 0..4 {
            let frame_id = (idx * 4 + step + 1) as u64;
            let ts = (frame_id as i64) * FRAME_DT_NS + 20_000_000;
            let out = stab.push_frame(
                FrameStabilizationInput {
                    frame_id,
                    stream: StreamKey {
                        camera: CameraId::new("2").unwrap(),
                        epoch: StreamEpoch(1),
                    },
                    geometry: geom,
                    valid_area: valid,
                    output_extent: out_4k,
                    timing: FrameTiming::new(FrameTimingParts {
                        exposure_start: SensorTimestamp::from_nanos(ts),
                        exposure: Duration::from_millis(6),
                        readout_skew: Duration::from_millis(12),
                        rows: 3072,
                    })
                    .unwrap(),
                    image_alignment: None,
                    user_zoom_crop: Some(*crop),
                    lens_facing: Some(LensFacing::Back),
                },
                None,
            );
            if let StabilizerOutput::Ready(frame) = out {
                assert!(frame.warp_grid.all_vertices_within_unit_bounds());
                last_grid = Some(frame.warp_grid);
            }
        }
        let g = last_grid.expect("grid ready");
        let u_span = (g.sample_sensor_uv(1.0, 0.5)[0] - g.sample_sensor_uv(0.0, 0.5)[0]).abs();
        widths.push((u_span, g.effective_crop_scale()));
    }
    assert!(
        widths[1].0 < widths[0].0 * 0.6,
        "2× должен быть заметно уже 1×: {widths:?}"
    );
    assert!(
        widths[2].0 < widths[1].0 * 0.6,
        "4× должен быть заметно уже 2×: {widths:?}"
    );
    assert!(widths[2].1 > widths[1].1 && widths[1].1 > widths[0].1);
}

#[test]
fn cam2_to_cam3_keeps_trajectory_and_flip_to_front_switches_cleanly_at_4k_and_1080p() {
    for out_extent in [PixelSize::new(3840, 2160), PixelSize::new(1920, 1080)] {
        let cfg = StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: StabilizationMode::Horizon,
                ..StabilizationSettings::default()
            },
            horizon_behavior: HorizonBehavior::Leveling,
            look_ahead_frames: 2,
            ois_mode: OisCompensationMode::HybridWithOis,
            horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            orientation_hint: VideoOrientationHint::Portrait90,
            ..StabilizerConfigSpec::default()
        })
        .expect("valid config");
        let mut stab = VideoStabilizer::new(cfg);
        feed_gentle_gyro(&mut stab, 200);

        let main_valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        };
        let uw_valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4000, 3000),
        };
        let front_valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(2304, 1728),
        };

        let geom_main = make_geometry(
            4096,
            3072,
            2865.85,
            SensorOrientation::Degrees90,
            LensFacing::Back,
            OpticalStabilization::ActiveUnreported,
        );
        let geom_uw = make_geometry(
            4000,
            3000,
            1651.3,
            SensorOrientation::Degrees90,
            LensFacing::Back,
            OpticalStabilization::Absent,
        );
        let geom_front = make_geometry(
            2304,
            1728,
            1615.0,
            SensorOrientation::Degrees270,
            LensFacing::Front,
            OpticalStabilization::Absent,
        );

        let mut frame_id = 1_u64;
        // 1. cam2 (main, OIS) — 3 кадра -> look-ahead заполнен, выдан 1-й.
        for _ in 0..3 {
            let ts = (frame_id as i64) * FRAME_DT_NS + 20_000_000;
            let _ = stab.push_frame(
                FrameStabilizationInput {
                    frame_id,
                    stream: StreamKey {
                        camera: CameraId::new("2").unwrap(),
                        epoch: StreamEpoch(1),
                    },
                    geometry: geom_main,
                    valid_area: main_valid,
                    output_extent: out_extent,
                    timing: FrameTiming::new(FrameTimingParts {
                        exposure_start: SensorTimestamp::from_nanos(ts),
                        exposure: Duration::from_millis(6),
                        readout_skew: Duration::from_millis(12),
                        rows: 3072,
                    })
                    .unwrap(),
                    image_alignment: None,
                    user_zoom_crop: None,
                    lens_facing: Some(LensFacing::Back),
                },
                None,
            );
            frame_id += 1;
        }
        assert_eq!(stab.pending_look_ahead_count(), 2);

        // 2. Бесшовный переход на ширик cam3 (no OIS) — look-ahead сохраняется, выдача идёт сразу.
        let ts_uw = (frame_id as i64) * FRAME_DT_NS + 20_000_000;
        let out_uw = stab.push_frame(
            FrameStabilizationInput {
                frame_id,
                stream: StreamKey {
                    camera: CameraId::new("3").unwrap(),
                    epoch: StreamEpoch(2),
                },
                geometry: geom_uw,
                valid_area: uw_valid,
                output_extent: out_extent,
                timing: FrameTiming::new(FrameTimingParts {
                    exposure_start: SensorTimestamp::from_nanos(ts_uw),
                    exposure: Duration::from_millis(6),
                    readout_skew: Duration::from_millis(12),
                    rows: 3000,
                })
                .unwrap(),
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: Some(LensFacing::Back),
            },
            None,
        );
        assert!(
            matches!(out_uw, StabilizerOutput::Ready(_)),
            "переход cam2->cam3 не сбрасывает очередь"
        );
        assert_eq!(stab.pending_look_ahead_count(), 2);
        frame_id += 1;

        // 3. Переворот на фронт cam1 (2304×1728, Front, no OIS) — сбрасывает старую заднюю очередь и
        //    строит безопасную сетку без чёрных краёв и без Horizon-переворота.
        let mut front_ready = None;
        for step in 0..4 {
            let ts = (frame_id as i64 + 10) * FRAME_DT_NS + (step as i64) * (FRAME_DT_NS * 2) + 20_000_000;
            let out = stab.push_frame(
                FrameStabilizationInput {
                    frame_id,
                    stream: StreamKey {
                        camera: CameraId::new("1").unwrap(),
                        epoch: StreamEpoch(3),
                    },
                    geometry: geom_front,
                    valid_area: front_valid,
                    output_extent: out_extent,
                    timing: FrameTiming::new(FrameTimingParts {
                        exposure_start: SensorTimestamp::from_nanos(ts),
                        exposure: Duration::from_millis(8),
                        readout_skew: Duration::from_millis(10),
                        rows: 1728,
                    })
                    .unwrap(),
                    image_alignment: None,
                    user_zoom_crop: Some(front_valid),
                    lens_facing: Some(LensFacing::Front),
                },
                None,
            );
            if step == 0 {
                assert!(
                    matches!(out, StabilizerOutput::Buffering { .. }),
                    "очередь сброшена при перевороте на фронт"
                );
            }
            if let StabilizerOutput::Ready(frame) = out {
                assert!(frame.warp_grid.all_vertices_within_unit_bounds());
                assert_eq!(frame.warp_grid.applied_roll_deg(), 0.0, "горизонт на фронте отключён");
                front_ready = Some(frame);
            }
            frame_id += 1;
        }
        assert!(front_ready.is_some());
    }
}
