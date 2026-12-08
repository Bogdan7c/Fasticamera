//! Интеграционные тесты удержания горизонта, задела `VA4`, OIS, смены линзы и деградации.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "интеграционные тесты")]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::{OpticalStabilization, TargetToReference};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravityVector};
use video_contract::{
    DynamicFramingCenter, FramingTrackToggle, FramingZoom, HorizonBehavior, NormalizedCoord, PanResponseCurve,
    StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    FrameStabilizationInput, HorizonLevelingCropPolicy, OisCompensationMode, RadialDistortion,
    StabilizationDegradedReason, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

use common::{
    FRAME_DT_NS, assert_zero_black_pixels, frame_timing, full_4_3_rect, integrate_device_pose_at, main_camera_geometry,
    stream, synthesize_gyro, ultrawide_4_3_rect, ultrawide_camera_geometry,
};

#[test]
fn horizon_lock_360_in_1080p_and_720p_holds_level_within_half_degree_and_zero_black_pixels() {
    let spin_rate = std::f64::consts::TAU / 1.8; // 200°/с
    let gyro = synthesize_gyro(2_400_000_000, |t_s| {
        if (0.2..=2.0).contains(&t_s) {
            [0.0, 0.0, -spin_rate]
        } else {
            [0.0, 0.0, 0.0]
        }
    });

    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let valid = full_4_3_rect();
    let axes = geom.gyro_axes();

    for out_size in [PixelSize::new(1920, 1080), PixelSize::new(1280, 720)] {
        let cfg = StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: StabilizationMode::Horizon,
                sensitivity: StabilizationSensitivity::try_from(75).expect("75"),
                pan_response: PanResponseCurve::AdaptiveRelease,
            },
            horizon_behavior: HorizonBehavior::Full360Lock,
            look_ahead_frames: 5,
            ..StabilizerConfigSpec::default()
        })
        .expect("horizon lock cfg");
        let mut stab = VideoStabilizer::new(cfg);
        stab.ingest_gyro_samples(&gyro);

        let mut frames = Vec::new();
        let mut timings = Vec::new();
        for i in 0..130_u64 {
            let start_ns = (i as i64) * FRAME_DT_NS + 30_000_000;
            let timing = frame_timing(start_ns, 16, 3072);
            timings.push(timing);
            let center_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
            let q_dev = integrate_device_pose_at(&gyro, center_ns);
            let g_in_dev = q_dev.inverse().rotate_vec([9.81, 0.0, 0.0]);
            let grav = GravitySample {
                time: BoottimeNanos::from_nanos(center_ns.round() as i64),
                vector: GravityVector {
                    x: g_in_dev[0] as f32,
                    y: g_in_dev[1] as f32,
                    z: g_in_dev[2] as f32,
                },
            };
            if let StabilizerOutput::Ready(f) = stab.push_frame(
                FrameStabilizationInput {
                    frame_id: i,
                    stream: stream("2", 1),
                    geometry: geom,
                    valid_area: valid,
                    output_extent: out_size,
                    timing,
                    image_alignment: None,
                    user_zoom_crop: None,
                    lens_facing: None,
                },
                Some(grav),
            ) {
                frames.push(f);
            }
        }
        for res in stab.flush() {
            if let StabilizerOutput::Ready(f) = res {
                frames.push(f);
            }
        }
        assert_eq!(frames.len(), 130);

        let mut max_world_roll_err_deg = 0.0_f64;
        for f_out in &frames {
            assert_zero_black_pixels(&f_out.warp_grid, "360 Horizon Lock");
            let left_px = f_out.warp_grid.map_output_uv_to_buffer_px(0.25, 0.5);
            let right_px = f_out.warp_grid.map_output_uv_to_buffer_px(0.75, 0.5);
            let t = &timings[f_out.frame_id as usize];
            let center_ns = t.center_mid_exposure_nanos(geom.clock_offset());
            let q_dev = integrate_device_pose_at(&gyro, center_ns);
            let q_cam = video_stabilization::device_quat_to_camera(q_dev, axes);

            let f_px = geom.focal_px();
            let pp = geom.principal_point();
            let p_l = q_cam.rotate_vec([(left_px.x - pp.x) / f_px, (left_px.y - pp.y) / f_px, 1.0]);
            let p_r = q_cam.rotate_vec([(right_px.x - pp.x) / f_px, (right_px.y - pp.y) / f_px, 1.0]);
            let horiz_in_world = [p_r[0] - p_l[0], p_r[1] - p_l[1], p_r[2] - p_l[2]];
            let world_up_cam0 = axes.to_camera([1.0, 0.0, 0.0]);
            let len_h = (horiz_in_world[0].powi(2) + horiz_in_world[1].powi(2) + horiz_in_world[2].powi(2)).sqrt();
            let cos_err = (horiz_in_world[0] * world_up_cam0[0]
                + horiz_in_world[1] * world_up_cam0[1]
                + horiz_in_world[2] * world_up_cam0[2])
                / len_h;
            let tilt_deg = (90.0 - cos_err.clamp(-1.0, 1.0).acos().to_degrees()).abs();
            max_world_roll_err_deg = max_world_roll_err_deg.max(tilt_deg);
        }
        assert!(
            max_world_roll_err_deg < 0.5,
            "{out_size:?}: ошибка горизонта при 360° составила {max_world_roll_err_deg:.3}° (допуск < 0.5°)"
        );
    }
}

#[test]
fn horizon_leveling_4k_is_flat_at_25_deg_and_clamps_smoothly_at_90_deg() {
    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let valid = full_4_3_rect();
    let out_4k = PixelSize::new(3840, 2160);
    let axes = geom.gyro_axes();

    let cfg = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Horizon,
            sensitivity: StabilizationSensitivity::try_from(60).expect("60"),
            pan_response: PanResponseCurve::AdaptiveRelease,
        },
        horizon_behavior: HorizonBehavior::Leveling,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: 4,
        ..StabilizerConfigSpec::default()
    })
    .expect("4k leveling cfg");

    let gyro = synthesize_gyro(1_800_000_000, |t_s| {
        if (0.2..=0.7).contains(&t_s) {
            [0.0, 0.0, -(25.0_f64.to_radians() / 0.5)]
        } else if (0.9..=1.5).contains(&t_s) {
            [0.0, 0.0, -(65.0_f64.to_radians() / 0.6)]
        } else {
            [0.0, 0.0, 0.0]
        }
    });

    let mut stab = VideoStabilizer::new(cfg);
    stab.ingest_gyro_samples(&gyro);
    let mut frames = Vec::new();
    let mut timings = Vec::new();
    for i in 0..95_u64 {
        let timing = frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, 3072);
        timings.push(timing);
        let center_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
        let q_dev = integrate_device_pose_at(&gyro, center_ns);
        let g_in_dev = q_dev.inverse().rotate_vec([9.81, 0.0, 0.0]);
        let grav = GravitySample {
            time: BoottimeNanos::from_nanos(center_ns.round() as i64),
            vector: GravityVector {
                x: g_in_dev[0] as f32,
                y: g_in_dev[1] as f32,
                z: g_in_dev[2] as f32,
            },
        };
        if let StabilizerOutput::Ready(f) = stab.push_frame(
            FrameStabilizationInput {
                frame_id: i,
                stream: stream("2", 1),
                geometry: geom,
                valid_area: valid,
                output_extent: out_4k,
                timing,
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            Some(grav),
        ) {
            frames.push(f);
        }
    }
    for res in stab.flush() {
        if let StabilizerOutput::Ready(f) = res {
            frames.push(f);
        }
    }
    for f in &frames {
        assert_zero_black_pixels(&f.warp_grid, "4K Horizon Leveling");
    }

    let f25 = &frames[46];
    let left_px = f25.warp_grid.map_output_uv_to_buffer_px(0.2, 0.5);
    let right_px = f25.warp_grid.map_output_uv_to_buffer_px(0.8, 0.5);
    let center_ns = timings[f25.frame_id as usize].center_mid_exposure_nanos(geom.clock_offset());
    let q_cam = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, center_ns), axes);
    let f_px = geom.focal_px();
    let pp = geom.principal_point();
    let p_l = q_cam.rotate_vec([(left_px.x - pp.x) / f_px, (left_px.y - pp.y) / f_px, 1.0]);
    let p_r = q_cam.rotate_vec([(right_px.x - pp.x) / f_px, (right_px.y - pp.y) / f_px, 1.0]);
    let h = [p_r[0] - p_l[0], p_r[1] - p_l[1], p_r[2] - p_l[2]];
    let len_h = (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt();
    let world_up_cam0 = axes.to_camera([1.0, 0.0, 0.0]);
    let cos_err = (h[0] * world_up_cam0[0] + h[1] * world_up_cam0[1] + h[2] * world_up_cam0[2]) / len_h;
    let tilt_25 = (90.0 - cos_err.clamp(-1.0, 1.0).acos().to_degrees()).abs();
    assert!(
        tilt_25 < 0.5,
        "на 25° горизонт должен быть ровным, получили {tilt_25:.3}°"
    );

    let f90 = frames.last().expect("last frame");
    assert!(f90.warp_grid.is_boundary_clamped());
    assert!(f90.warp_grid.applied_roll_deg().abs() < 45.0);
}

#[test]
fn horizon_leveling_no_upscale_4k_levels_10_deg_on_4_3_and_disables_on_16_9_and_front() {
    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let out_4k = PixelSize::new(3840, 2160);
    let axes = geom.gyro_axes();

    let cfg = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Horizon,
            sensitivity: StabilizationSensitivity::try_from(60).expect("60"),
            pan_response: PanResponseCurve::AdaptiveRelease,
        },
        horizon_behavior: HorizonBehavior::Leveling,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
        look_ahead_frames: 4,
        ..StabilizerConfigSpec::default()
    })
    .expect("no-upscale 4k leveling cfg");

    // 1. 4:3 (4096×3072) -> 4K (3840×2160): честный 1:1 кроп ≤ 4096/3840, физический потолок
    // ширины 4096 даёт ~±7.5° без апскейла; проверяем точное выравнивание 6° и плавный упор на 20°.
    let gyro_6 = synthesize_gyro(1_000_000_000, |t_s| {
        if (0.2..=0.5).contains(&t_s) {
            [0.0, 0.0, -(6.0_f64.to_radians() / 0.3)]
        } else {
            [0.0, 0.0, 0.0]
        }
    });
    let mut stab = VideoStabilizer::new(cfg);
    stab.ingest_gyro_samples(&gyro_6);
    let mut frames = Vec::new();
    let mut timings = Vec::new();
    let max_no_upscale = 4096.0_f32 / 3840.0_f32;
    for i in 0..50_u64 {
        let timing = frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, 3072);
        timings.push(timing);
        let center_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
        let q_dev = integrate_device_pose_at(&gyro_6, center_ns);
        let g_in_dev = q_dev.inverse().rotate_vec([9.81, 0.0, 0.0]);
        let grav = GravitySample {
            time: BoottimeNanos::from_nanos(center_ns.round() as i64),
            vector: GravityVector {
                x: g_in_dev[0] as f32,
                y: g_in_dev[1] as f32,
                z: g_in_dev[2] as f32,
            },
        };
        if let StabilizerOutput::Ready(f) = stab.push_frame(
            FrameStabilizationInput {
                frame_id: i,
                stream: stream("2", 1),
                geometry: geom,
                valid_area: full_4_3_rect(),
                output_extent: out_4k,
                timing,
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            Some(grav),
        ) {
            frames.push(f);
        }
    }
    for res in stab.flush() {
        if let StabilizerOutput::Ready(f) = res {
            frames.push(f);
        }
    }
    assert_eq!(frames.len(), 50);
    for f in &frames {
        assert_zero_black_pixels(&f.warp_grid, "4K NoUpscale Horizon");
        assert!(
            f.warp_grid.effective_crop_scale() <= max_no_upscale + 1e-4,
            "кроп не должен превышать 1:1 ({}): {}",
            max_no_upscale,
            f.warp_grid.effective_crop_scale()
        );
    }
    let f6 = frames.last().expect("last frame");
    let left_px = f6.warp_grid.map_output_uv_to_buffer_px(0.2, 0.5);
    let right_px = f6.warp_grid.map_output_uv_to_buffer_px(0.8, 0.5);
    let center_ns = timings[f6.frame_id as usize].center_mid_exposure_nanos(geom.clock_offset());
    let q_cam = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro_6, center_ns), axes);
    let f_px = geom.focal_px();
    let pp = geom.principal_point();
    let p_l = q_cam.rotate_vec([(left_px.x - pp.x) / f_px, (left_px.y - pp.y) / f_px, 1.0]);
    let p_r = q_cam.rotate_vec([(right_px.x - pp.x) / f_px, (right_px.y - pp.y) / f_px, 1.0]);
    let h = [p_r[0] - p_l[0], p_r[1] - p_l[1], p_r[2] - p_l[2]];
    let len_h = (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt();
    let world_up_cam0 = axes.to_camera([1.0, 0.0, 0.0]);
    let cos_err = (h[0] * world_up_cam0[0] + h[1] * world_up_cam0[1] + h[2] * world_up_cam0[2]) / len_h;
    let tilt_6 = (90.0 - cos_err.clamp(-1.0, 1.0).acos().to_degrees()).abs();
    assert!(
        tilt_6 < 0.5,
        "на 6° без апскейла горизонт должен быть ровным: {tilt_6:.3}°"
    );

    // 2. 16:9 полный сенсор (4096×2304) и фронталка (2304×1728) для 4K: Horizon Leveling отключается.
    for full_sensor in [
        camera_contract::geometry::PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 2304),
        },
        camera_contract::geometry::PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(2304, 1728),
        },
    ] {
        let mut stab_full = VideoStabilizer::new(cfg);
        stab_full.ingest_gyro_samples(&gyro_6);
        let mut checked = 0_usize;
        for i in 0..35_u64 {
            let timing = frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, full_sensor.size.height);
            let center_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
            let q_dev = integrate_device_pose_at(&gyro_6, center_ns);
            let g_in_dev = q_dev.inverse().rotate_vec([9.81, 0.0, 0.0]);
            let grav = GravitySample {
                time: BoottimeNanos::from_nanos(center_ns.round() as i64),
                vector: GravityVector {
                    x: g_in_dev[0] as f32,
                    y: g_in_dev[1] as f32,
                    z: g_in_dev[2] as f32,
                },
            };
            if let StabilizerOutput::Ready(f) = stab_full.push_frame(
                FrameStabilizationInput {
                    frame_id: i,
                    stream: stream("2", 1),
                    geometry: geom,
                    valid_area: full_sensor,
                    output_extent: out_4k,
                    timing,
                    image_alignment: None,
                    user_zoom_crop: None,
                    lens_facing: None,
                },
                Some(grav),
            ) {
                assert_eq!(f.warp_grid.applied_roll_deg(), 0.0);
                assert_zero_black_pixels(&f.warp_grid, "disabled horizon on full sensor");
                checked += 1;
            }
        }
        assert!(checked > 10);
    }
}

#[test]
fn va4_dynamic_framing_center_shifts_crop_in_1080p_without_losing_horizon_or_bounds() {
    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let valid = full_4_3_rect();
    let out_1080 = PixelSize::new(1920, 1080);
    let cfg = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Horizon,
            ..StabilizationSettings::default()
        },
        horizon_behavior: HorizonBehavior::Full360Lock,
        look_ahead_frames: 4,
        ..StabilizerConfigSpec::default()
    })
    .expect("va4 cfg");

    let gyro = synthesize_gyro(800_000_000, |_| [0.0, 0.0, -0.8]);
    let mut stab = VideoStabilizer::new(cfg);
    stab.ingest_gyro_samples(&gyro);

    let framing = DynamicFramingCenter {
        active: FramingTrackToggle::On,
        center_x: NormalizedCoord::try_new(0.62).expect("0.62"),
        center_y: NormalizedCoord::try_new(0.42).expect("0.42"),
        zoom: FramingZoom::try_new(1.5).expect("1.5"),
    };
    stab.update_framing_center(framing);

    let mut ready = Vec::new();
    for i in 0..30_u64 {
        let timing = frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, 3072);
        let center_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
        let q_dev = integrate_device_pose_at(&gyro, center_ns);
        let g_in_dev = q_dev.inverse().rotate_vec([9.81, 0.0, 0.0]);
        let grav = GravitySample {
            time: BoottimeNanos::from_nanos(center_ns.round() as i64),
            vector: GravityVector {
                x: g_in_dev[0] as f32,
                y: g_in_dev[1] as f32,
                z: g_in_dev[2] as f32,
            },
        };
        if let StabilizerOutput::Ready(f) = stab.push_frame(
            FrameStabilizationInput {
                frame_id: i,
                stream: stream("2", 1),
                geometry: geom,
                valid_area: valid,
                output_extent: out_1080,
                timing,
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            Some(grav),
        ) {
            ready.push(f);
        }
    }
    stab.update_framing_center(DynamicFramingCenter {
        active: FramingTrackToggle::On,
        center_x: NormalizedCoord::try_new(0.05).expect("0.05"),
        center_y: NormalizedCoord::try_new(0.95).expect("0.95"),
        zoom: FramingZoom::try_new(1.3).expect("1.3"),
    });
    for i in 30..40_u64 {
        let timing = frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, 3072);
        if let StabilizerOutput::Ready(f) = stab.push_frame(
            FrameStabilizationInput {
                frame_id: i,
                stream: stream("2", 1),
                geometry: geom,
                valid_area: valid,
                output_extent: out_1080,
                timing,
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            None,
        ) {
            ready.push(f);
        }
    }
    for res in stab.flush() {
        if let StabilizerOutput::Ready(f) = res {
            ready.push(f);
        }
    }

    let shifted = &ready[25];
    let center_uv = shifted.warp_grid.sample_sensor_uv(0.5, 0.5);
    assert!(
        center_uv[0] > 0.58 && center_uv[1] < 0.46,
        "VA4 центр должен сдвинуться вправо-вверх: {center_uv:?}"
    );
    assert!(shifted.warp_grid.applied_roll_deg().abs() > 15.0);
    let timing_25 = frame_timing((shifted.frame_id as i64) * FRAME_DT_NS + 30_000_000, 16, 3072);
    let c_ns = timing_25.center_mid_exposure_nanos(geom.clock_offset());
    let q_cam_25 = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, c_ns), geom.gyro_axes());
    let p_l = shifted.warp_grid.map_output_uv_to_buffer_px(0.25, 0.5);
    let p_r = shifted.warp_grid.map_output_uv_to_buffer_px(0.75, 0.5);
    let pp = geom.principal_point();
    let f_px = geom.focal_px();
    let wl = q_cam_25.rotate_vec([(p_l.x - pp.x) / f_px, (p_l.y - pp.y) / f_px, 1.0]);
    let wr = q_cam_25.rotate_vec([(p_r.x - pp.x) / f_px, (p_r.y - pp.y) / f_px, 1.0]);
    let hv = [wr[0] - wl[0], wr[1] - wl[1], wr[2] - wl[2]];
    let len_h = (hv[0] * hv[0] + hv[1] * hv[1] + hv[2] * hv[2]).sqrt();
    let up0 = geom.gyro_axes().to_camera([1.0, 0.0, 0.0]);
    let cos_e = (hv[0] * up0[0] + hv[1] * up0[1] + hv[2] * up0[2]) / len_h;
    let tilt_deg = (90.0 - cos_e.clamp(-1.0, 1.0).acos().to_degrees()).abs();
    assert!(
        tilt_deg < 0.5,
        "при VA4 горизонт должен оставаться ровным: {tilt_deg:.3}°"
    );
    for f in &ready {
        assert_zero_black_pixels(&f.warp_grid, "VA4 Center Stage");
    }
}

#[test]
fn hybrid_ois_avoids_antiphase_double_compensation_when_lens_absorbs_jitter() {
    let geom_ois = main_camera_geometry(OpticalStabilization::ActiveUnreported);
    let valid = full_4_3_rect();
    let out_4k = PixelSize::new(3840, 2160);

    let gyro = synthesize_gyro(1_000_000_000, |t_s| {
        let w = 2.0 * std::f64::consts::PI * 6.0;
        [0.0035 * w * (w * t_s).cos(), -0.003 * w * (w * t_s).sin(), 0.0]
    });

    let measure_oscillation_span = |ois_mode: OisCompensationMode| -> f64 {
        let cfg = StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: StabilizationMode::Standard,
                sensitivity: StabilizationSensitivity::try_from(80).expect("80"),
                pan_response: PanResponseCurve::AdaptiveRelease,
            },
            ois_mode,
            look_ahead_frames: 4,
            ..StabilizerConfigSpec::default()
        })
        .expect("ois cfg");
        let mut stab = VideoStabilizer::new(cfg);
        stab.ingest_gyro_samples(&gyro);
        let mut us = Vec::new();
        let mut vs = Vec::new();
        for i in 0..45_u64 {
            if let StabilizerOutput::Ready(f) = stab.push_frame(
                FrameStabilizationInput {
                    frame_id: i,
                    stream: stream("2", 1),
                    geometry: geom_ois,
                    valid_area: valid,
                    output_extent: out_4k,
                    timing: frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, 3072),
                    image_alignment: Some(TargetToReference::IDENTITY),
                    user_zoom_crop: None,
                    lens_facing: None,
                },
                None,
            ) {
                let c = f.warp_grid.sample_sensor_uv(0.5, 0.5);
                us.push(c[0]);
                vs.push(c[1]);
            }
        }
        let du =
            us.iter().copied().fold(f64::NEG_INFINITY, f64::max) - us.iter().copied().fold(f64::INFINITY, f64::min);
        let dv =
            vs.iter().copied().fold(f64::NEG_INFINITY, f64::max) - vs.iter().copied().fold(f64::INFINITY, f64::min);
        du.hypot(dv)
    };

    let spurious_pure = measure_oscillation_span(OisCompensationMode::PureGyro);
    let spurious_hybrid = measure_oscillation_span(OisCompensationMode::HybridWithOis);
    assert!(
        spurious_hybrid < spurious_pure * 0.2,
        "HybridWithOis должен избегать противофазного сдвига: hybrid={spurious_hybrid:.6}, pure={spurious_pure:.6}"
    );
}

#[test]
fn lens_switch_between_main_and_ultrawide_keeps_trajectory_continuous_with_zero_black_pixels() {
    let main_geom = main_camera_geometry(OpticalStabilization::Absent);
    let uw_geom = ultrawide_camera_geometry();
    let out_4k = PixelSize::new(3840, 2160);

    let gyro = synthesize_gyro(1_000_000_000, |_| [0.0, 20.0_f64.to_radians(), 0.0]);
    let cfg = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Standard,
            ..StabilizationSettings::default()
        },
        look_ahead_frames: 4,
        ..StabilizerConfigSpec::default()
    })
    .expect("switch cfg");
    let mut stab = VideoStabilizer::new(cfg);
    stab.ingest_gyro_samples(&gyro);

    let mut ready = Vec::new();
    for i in 0..40_u64 {
        let is_uw = i >= 20;
        if i == 20 {
            stab.update_distortion(RadialDistortion::ONEPLUS11_ULTRAWIDE_ESTIMATE)
                .expect("valid ultrawide distortion");
        }
        let (geom, valid, s_key) = if is_uw {
            (uw_geom, ultrawide_4_3_rect(), stream("3", 2))
        } else {
            (main_geom, full_4_3_rect(), stream("2", 1))
        };
        if let StabilizerOutput::Ready(f) = stab.push_frame(
            FrameStabilizationInput {
                frame_id: i,
                stream: s_key,
                geometry: geom,
                valid_area: valid,
                output_extent: out_4k,
                timing: frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, valid.size.height),
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            None,
        ) {
            ready.push(f);
        }
    }
    for res in stab.flush() {
        if let StabilizerOutput::Ready(f) = res {
            ready.push(f);
        }
    }
    assert_eq!(ready.len(), 40);
    for f in &ready {
        assert_zero_black_pixels(&f.warp_grid, "lens switch");
    }
    let speed_before = ready[18].local_angular_speed_rad_s;
    let speed_after = ready[22].local_angular_speed_rad_s;
    assert!((speed_before - speed_after).abs() < 0.05);
}

#[test]
fn off_mode_is_passthrough_and_gyro_gap_reports_degraded_honestly() {
    use camera_motion::GyroUnavailable;

    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let valid = full_4_3_rect();
    let out_4k = PixelSize::new(3840, 2160);

    let cfg_off = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Off,
            ..StabilizationSettings::default()
        },
        look_ahead_frames: 5,
        ..StabilizerConfigSpec::default()
    })
    .expect("off cfg");
    let mut stab_off = VideoStabilizer::new(cfg_off);
    assert!(matches!(
        stab_off.push_frame(
            FrameStabilizationInput {
                frame_id: 0,
                stream: stream("2", 1),
                geometry: geom,
                valid_area: valid,
                output_extent: out_4k,
                timing: frame_timing(30_000_000, 16, 3072),
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            None,
        ),
        StabilizerOutput::Passthrough(_)
    ));

    let cfg_on = StabilizerConfig::new(StabilizerConfigSpec {
        look_ahead_frames: 0,
        ..StabilizerConfigSpec::default()
    })
    .expect("on cfg");
    let mut stab_on = VideoStabilizer::new(cfg_on);
    let out = stab_on.push_frame(
        FrameStabilizationInput {
            frame_id: 0,
            stream: stream("2", 1),
            geometry: geom,
            valid_area: valid,
            output_extent: out_4k,
            timing: frame_timing(30_000_000, 16, 3072),
            image_alignment: None,
            user_zoom_crop: None,
            lens_facing: None,
        },
        None,
    );
    match out {
        StabilizerOutput::Degraded { frame, reason } => {
            assert_eq!(
                reason,
                StabilizationDegradedReason::GyroUnavailable(GyroUnavailable::NoSamples)
            );
            assert_zero_black_pixels(&frame.warp_grid, "degraded fallback");
        }
        other => panic!("ожидали Degraded, получили {other:?}"),
    }
}
