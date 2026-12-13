//! Перевод фактов стабилизатора в `stab_frame`: каждый факт — в своё поле (в тесте у фактов нарочно разные значения).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::{CameraId, LensFacing};
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameTiming, FrameTimingParts, GyroAxes,
    GyroUnavailable, OpticalStabilization, StreamEpoch, StreamKey,
};
use frame_journal::record::{StabGridSource, StabMode, StabOutcome, StabilizationRecord};
use shell_contract::clock::BoottimeNanos;
use video_contract::{StabilizationMode, StabilizationSettings};
use video_stabilization::trajectory::SmoothingWindowFacts;
use video_stabilization::{
    FrameStabilizationInput, GridSource, StabilizationDegradedReason, StabilizedFrame, StabilizerConfig,
    StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

use super::*;
use crate::vulkan_backend::camera::journal::stabilization::StabilizerInstance;

/// Настоящий выходной кадр стабилизатора (режим `Off` выдаёт его сразу, без гироскопа).
fn real_frame() -> StabilizedFrame {
    let spec = StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Off,
            ..StabilizationSettings::default()
        },
        ..StabilizerConfigSpec::default()
    };
    let mut stabilizer = VideoStabilizer::new(StabilizerConfig::new(spec).unwrap());
    let input = FrameStabilizationInput {
        frame_id: 5,
        stream: StreamKey {
            camera: CameraId::new("0").unwrap(),
            epoch: StreamEpoch(1),
        },
        geometry: CameraGeometry::new(CameraGeometrySpec {
            focal_px: 3000.0,
            principal_point: BufferPoint::new(2048.0, 1536.0),
            gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
            stabilization: OpticalStabilization::Absent,
            clock_offset: ClockOffset::ZERO,
        })
        .unwrap(),
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        },
        output_extent: PixelSize::new(3840, 2160),
        timing: FrameTiming::new(FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(1_000_000),
            exposure: std::time::Duration::from_millis(8),
            readout_skew: std::time::Duration::from_millis(12),
            rows: 3072,
        })
        .unwrap(),
        image_alignment: None,
        user_zoom_crop: None,
        lens_facing: Some(LensFacing::Back),
    };
    match stabilizer.push_frame(input, None) {
        StabilizerOutput::Passthrough(frame) => frame,
        other => panic!("режим Off обязан выдать кадр сразу: {other:?}"),
    }
}

fn frame_record(frame: &StabilizedFrame, outcome: &OutputOutcome) -> frame_journal::record::StabFrameRecord {
    let facts = OutputFacts {
        key: FrameKey {
            seq: 41,
            sensor_ns: 4_100,
        },
        outcome,
        frame,
        shader_grid: None,
    };
    match build_frame_record(StabilizerInstance::numbered(3), StabMode::Horizon, &facts) {
        StabilizationRecord::StabFrame(record) => record,
        other => panic!("ожидалась запись выхода: {other:?}"),
    }
}

#[test]
fn the_boundary_flag_and_the_clamp_flag_are_two_separate_facts() {
    let mut frame = real_frame();
    frame.facts.grid_boundary_flag = true;
    frame.facts.clamped = false;
    let record = frame_record(&frame, &OutputOutcome::Passthrough);
    assert!(
        record.grid_boundary_flag,
        "признак сетки — то, что считает старый счётчик"
    );
    assert!(!record.clamped);

    frame.facts.grid_boundary_flag = false;
    frame.facts.clamped = true;
    let record = frame_record(&frame, &OutputOutcome::Passthrough);
    assert!(!record.grid_boundary_flag);
    assert!(record.clamped, "упор ограничителя — отдельный факт");
}

#[test]
fn every_grid_source_keeps_its_own_name() {
    let mut frame = real_frame();
    let expected = [
        (GridSource::Solved, StabGridSource::Solved),
        (GridSource::FallbackIdentity, StabGridSource::FallbackIdentity),
        (GridSource::Unsolved, StabGridSource::Unsolved),
    ];
    for (source, label) in expected {
        frame.facts.grid_source = source;
        assert_eq!(frame_record(&frame, &OutputOutcome::Passthrough).grid_source, label);
    }
}

#[test]
fn measured_facts_land_in_their_own_fields_with_the_output_key() {
    let mut frame = real_frame();
    frame.facts.auto_zoom = 1.25;
    frame.facts.crop_scale = 1.5;
    frame.facts.limiter_offsets_rad = [0.001, -0.002, 0.003];
    frame.facts.look_ahead = SmoothingWindowFacts {
        future_frames: 6,
        future_span_ns: 100_000_000,
        past_span_ns: 600_000_000,
        half_width_ns: 200_000_000,
        narrowing: 0.5,
    };
    frame.local_angular_speed_rad_s = 0.75;
    let record = frame_record(&frame, &OutputOutcome::Ready);

    assert_eq!(
        (record.instance, record.frame_id, record.seq, record.sensor_ns),
        (3, 5, 41, 4_100)
    );
    assert_eq!(record.mode, StabMode::Horizon);
    assert_eq!(record.outcome, StabOutcome::Ready);
    assert_eq!(record.correction, frame.facts.correction_rad());
    assert_eq!((record.auto_zoom, record.crop_scale), (1.25, 1.5));
    assert_eq!(record.limiter, [0.001, -0.002, 0.003]);
    assert_eq!(
        (
            record.look_ahead.future_frames,
            record.look_ahead.future_span_ns,
            record.look_ahead.past_span_ns,
            record.look_ahead.half_width_ns,
            record.look_ahead.narrowing,
        ),
        (6, 100_000_000, 600_000_000, 200_000_000, 0.5)
    );
    assert_eq!(record.angular_speed_rad_s, 0.75);
    assert_eq!(record.edge_margin_px, frame.edge_margin_px());
    assert_eq!(record.grid_shift_max_px, frame.grid_shift_max_px());
}

#[test]
fn a_degraded_output_carries_the_reason_and_the_hole_bounds_and_the_others_carry_none() {
    let frame = real_frame();
    let gap = StabilizationDegradedReason::GyroUnavailable(GyroUnavailable::Gap {
        missing_from: BoottimeNanos::from_nanos(100),
        missing_to: BoottimeNanos::from_nanos(900),
    });
    let degraded = frame_record(&frame, &OutputOutcome::Degraded(gap));
    assert_eq!(degraded.outcome, StabOutcome::Degraded);
    assert_eq!(degraded.reason, Some(frame_journal::record::StabDegradedReason::Gap));
    assert_eq!((degraded.gap_from_ns, degraded.gap_to_ns), (Some(100), Some(900)));

    let silent = StabilizationDegradedReason::GyroUnavailable(GyroUnavailable::NoSamples);
    let no_samples = frame_record(&frame, &OutputOutcome::Degraded(silent));
    assert_eq!(
        no_samples.reason,
        Some(frame_journal::record::StabDegradedReason::NoSamples)
    );
    assert_eq!((no_samples.gap_from_ns, no_samples.gap_to_ns), (None, None));

    let ready = frame_record(&frame, &OutputOutcome::Passthrough);
    assert_eq!((ready.reason, ready.gap_from_ns), (None, None));
    assert_eq!(ready.outcome, StabOutcome::Passthrough);
}

#[test]
fn the_file_tilt_without_a_horizon_reference_is_not_a_number_and_not_zero() {
    // Режим `Off`: опоры горизонта нет, наклон завала измерить нечем — это `NaN` (в журнале `null`), а не «ровно».
    let record = frame_record(&real_frame(), &OutputOutcome::Passthrough);
    assert!(record.horizon.file_tilt_rad.is_nan());
    assert!(record.horizon.camera_roll_rad.is_none());
}
