//! Интеграционные тесты тряски 5 Гц + rolling shutter и панорамы 90° с `look-ahead`.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "интеграционные тесты")]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings};
use video_stabilization::{
    FrameStabilizationInput, StabilizedFrame, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

use common::{
    FRAME_DT_NS, assert_zero_black_pixels, frame_timing, full_4_3_rect, integrate_device_pose_at, main_camera_geometry,
    stream, synthesize_gyro,
};

#[test]
fn five_hz_shake_with_16ms_rolling_shutter_straightens_vertical_line_under_half_pixel() {
    let freq_hz = 5.0_f64;
    let amp_rad = 0.045_f64;
    let omega = 2.0 * std::f64::consts::PI * freq_hz;
    let gyro = synthesize_gyro(1_500_000_000, |t_s| [amp_rad * omega * (omega * t_s).cos(), 0.0, 0.0]);

    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let valid = full_4_3_rect();
    let out_size = PixelSize::new(3840, 2160);
    let config = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Action,
            sensitivity: StabilizationSensitivity::try_from(95).expect("95"),
            pan_response: PanResponseCurve::LockedHold,
        },
        look_ahead_frames: 5,
        ..StabilizerConfigSpec::default()
    })
    .expect("config");

    let mut stab = VideoStabilizer::new(config);
    stab.ingest_gyro_samples(&gyro);

    let mut outputs = Vec::new();
    let mut timings = Vec::new();
    for frame_idx in 0..50_u64 {
        let start_ns = (frame_idx as i64) * FRAME_DT_NS + 50_000_000;
        let timing = frame_timing(start_ns, 16, 3072);
        timings.push(timing);
        let out = stab.push_frame(
            FrameStabilizationInput {
                frame_id: frame_idx,
                stream: stream("2", 1),
                geometry: geom,
                valid_area: valid,
                output_extent: out_size,
                timing,
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            None,
        );
        if let StabilizerOutput::Ready(frame) = out {
            outputs.push(frame);
        }
    }
    for out in stab.flush() {
        if let StabilizerOutput::Ready(frame) = out {
            outputs.push(frame);
        }
    }
    assert_eq!(outputs.len(), 50);

    let probe_frame = &outputs[21];
    let probe_timing = &timings[probe_frame.frame_id as usize];
    assert_zero_black_pixels(&probe_frame.warp_grid, "5Hz RS test");

    let f = geom.focal_px();
    let pp = geom.principal_point();
    let axes = geom.gyro_axes();
    let mut world_x_px = Vec::new();
    let mut unstabilized_x_px = Vec::new();

    for step in 1..=9 {
        let v_out = f64::from(step) * 0.1;
        let buf_pt = probe_frame.warp_grid.map_output_uv_to_buffer_px(0.5, v_out);
        let row_time = probe_timing.row_mid_exposure_nanos(buf_pt.y, geom.clock_offset());
        let q_cam_row = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, row_time), axes);
        let d_cam = [(buf_pt.x - pp.x) / f, (buf_pt.y - pp.y) / f, 1.0];
        let d_world = q_cam_row.rotate_vec(d_cam);
        world_x_px.push(f * (d_world[0] / d_world[2]));

        let raw_y = f64::from(valid.size.height) * (0.125 + 0.75 * v_out);
        let raw_row_time = probe_timing.row_mid_exposure_nanos(raw_y, geom.clock_offset());
        let q_cam_raw = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, raw_row_time), axes);
        let d_world_raw = q_cam_raw.rotate_vec([0.0, (raw_y - pp.y) / f, 1.0]);
        unstabilized_x_px.push(f * (d_world_raw[0] / d_world_raw[2]));
    }

    let spread_stab = world_x_px.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - world_x_px.iter().copied().fold(f64::INFINITY, f64::min);
    let spread_raw = unstabilized_x_px.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - unstabilized_x_px.iter().copied().fold(f64::INFINITY, f64::min);

    assert!(
        spread_raw > 20.0,
        "без стаба желе должно быть > 20 px, вышло {spread_raw:.2}"
    );
    assert!(
        spread_stab < 0.5,
        "остаточная нелинейность/желе rolling shutter должна быть < 0.5 px, получили {spread_stab:.4} px"
    );

    let mut stab_center_x = Vec::new();
    let mut raw_center_x = Vec::new();
    for frame in &outputs[15..35] {
        let t = &timings[frame.frame_id as usize];
        let pt = frame.warp_grid.map_output_uv_to_buffer_px(0.5, 0.5);
        let row_time = t.row_mid_exposure_nanos(pt.y, geom.clock_offset());
        let q_cam = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, row_time), axes);
        let d_world = q_cam.rotate_vec([(pt.x - pp.x) / f, (pt.y - pp.y) / f, 1.0]);
        stab_center_x.push(f * (d_world[0] / d_world[2]));

        let c_time = t.center_mid_exposure_nanos(geom.clock_offset());
        let q_cam_raw = video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, c_time), axes);
        let d_raw = q_cam_raw.rotate_vec([0.0, 0.0, 1.0]);
        raw_center_x.push(f * (d_raw[0] / d_raw[2]));
    }
    let amp_stab = stab_center_x.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - stab_center_x.iter().copied().fold(f64::INFINITY, f64::min);
    let amp_raw = raw_center_x.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - raw_center_x.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(
        amp_stab < amp_raw * 0.35,
        "стабилизатор обязан гасить тряску 5 Гц: amp_stab={amp_stab:.2} px, amp_raw={amp_raw:.2} px"
    );
}

#[test]
fn pan_90_degrees_stop_with_look_ahead_has_no_overshoot_and_respects_curve_modes() {
    let turn_start_s = 0.25_f64;
    let turn_dur_s = 0.35_f64;
    let gyro = synthesize_gyro(1_400_000_000, |t_s| {
        if t_s >= turn_start_s && t_s <= turn_start_s + turn_dur_s {
            let phase = (t_s - turn_start_s) / turn_dur_s;
            let speed = (std::f64::consts::FRAC_PI_2 / turn_dur_s) * (1.0 - (2.0 * std::f64::consts::PI * phase).cos());
            [0.0, speed, 0.0]
        } else {
            [0.0, 0.0, 0.0]
        }
    });

    let geom = main_camera_geometry(OpticalStabilization::Absent);
    let valid = full_4_3_rect();
    let out_size = PixelSize::new(3840, 2160);

    let run_curve = |curve: PanResponseCurve| -> Vec<StabilizedFrame> {
        let cfg = StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: StabilizationMode::Action,
                sensitivity: StabilizationSensitivity::try_from(85).expect("85"),
                pan_response: curve,
            },
            look_ahead_frames: 5,
            ..StabilizerConfigSpec::default()
        })
        .expect("cfg");
        let mut stab = VideoStabilizer::new(cfg);
        stab.ingest_gyro_samples(&gyro);
        let mut out = Vec::new();
        for i in 0..70_u64 {
            let res = stab.push_frame(
                FrameStabilizationInput {
                    frame_id: i,
                    stream: stream("2", 1),
                    geometry: geom,
                    valid_area: valid,
                    output_extent: out_size,
                    timing: frame_timing((i as i64) * FRAME_DT_NS + 30_000_000, 16, 3072),
                    image_alignment: None,
                    user_zoom_crop: None,
                    lens_facing: None,
                },
                None,
            );
            match res {
                StabilizerOutput::Buffering { .. } => {}
                StabilizerOutput::Ready(frame) => out.push(frame),
                other => panic!("неожиданный ответ: {other:?}"),
            }
        }
        for res in stab.flush() {
            if let StabilizerOutput::Ready(frame) = res {
                out.push(frame);
            }
        }
        out
    };

    let adaptive = run_curve(PanResponseCurve::AdaptiveRelease);
    let locked = run_curve(PanResponseCurve::LockedHold);
    assert_eq!(adaptive.len(), 70);
    assert_eq!(locked.len(), 70);

    for frame in adaptive.iter().chain(locked.iter()) {
        assert_zero_black_pixels(&frame.warp_grid, "90deg pan");
    }

    let mut world_angles_deg = Vec::with_capacity(locked.len());
    for frame in &locked {
        let timing = frame_timing((frame.frame_id as i64) * FRAME_DT_NS + 30_000_000, 16, 3072);
        let center_ns = timing.center_mid_exposure_nanos(geom.clock_offset());
        let q_cam =
            video_stabilization::device_quat_to_camera(integrate_device_pose_at(&gyro, center_ns), geom.gyro_axes());
        let pt = frame.warp_grid.map_output_uv_to_buffer_px(0.5, 0.5);
        let pp = geom.principal_point();
        let f = geom.focal_px();
        let d_world = q_cam.rotate_vec([(pt.x - pp.x) / f, (pt.y - pp.y) / f, 1.0]);
        let angle_deg = d_world[1].atan2(d_world[2]).to_degrees();
        world_angles_deg.push(angle_deg);
    }
    assert!(
        world_angles_deg.iter().all(|&a| (-0.05..=90.05).contains(&a)),
        "обнаружен перехлёст за 0°..90°: min={:.3}, max={:.3}",
        world_angles_deg.iter().copied().fold(f64::INFINITY, f64::min),
        world_angles_deg.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    );

    let mid_pan_uv_adaptive = adaptive[22].warp_grid.sample_sensor_uv(0.5, 0.5)[0];
    let mid_pan_uv_locked = locked[22].warp_grid.sample_sensor_uv(0.5, 0.5)[0];
    let shift_adaptive = (mid_pan_uv_adaptive - 0.5).abs();
    let shift_locked = (mid_pan_uv_locked - 0.5).abs();
    assert!(
        shift_adaptive <= shift_locked + 1e-4,
        "AdaptiveRelease должен отпускать не меньше LockedHold: {shift_adaptive:.4} vs {shift_locked:.4}"
    );
}
