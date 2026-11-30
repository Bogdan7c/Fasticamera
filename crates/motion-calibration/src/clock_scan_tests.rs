use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use camera_motion::{CameraGeometrySpec, FrameTimingParts, GyroAxes, MotionConfig, OpticalStabilization};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::AngularVelocity;

use super::*;

fn geometry() -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: 1000.0,
        principal_point: BufferPoint::new(500.0, 400.0),
        gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
        stabilization: OpticalStabilization::Absent,
        clock_offset: ClockOffset::ZERO,
    })
    .unwrap()
}

fn timing(start_ms: i64) -> FrameTiming {
    FrameTiming::new(FrameTimingParts {
        exposure_start: SensorTimestamp::from_nanos(start_ms * 1_000_000),
        exposure: Duration::from_millis(4),
        readout_skew: Duration::ZERO,
        rows: 800,
    })
    .unwrap()
}

/// Гироскоп с синусоидальной скоростью; метка `t` несёт скорость момента `t − lag`.
fn samples(lag_ms: f64) -> Vec<GyroSample> {
    (0..400)
        .map(|step| {
            let label_ms = f64::from(step) * 2.5;
            let seconds = (label_ms - lag_ms) * 1e-3;
            GyroSample {
                time: BoottimeNanos::from_nanos((label_ms * 1e6) as i64),
                velocity: AngularVelocity {
                    x_rad_per_s: (0.8 * (2.0 * std::f64::consts::PI * 4.0 * seconds).sin()) as f32,
                    y_rad_per_s: (0.6 * (2.0 * std::f64::consts::PI * 3.0 * seconds).cos()) as f32,
                    z_rad_per_s: 0.0,
                },
            }
        })
        .collect()
}

/// Эталонный сдвиг центра: тот же гироскоп, часы поправлены на `true_offset_ms`.
fn reference_shift(
    geometry: &CameraGeometry,
    reference: &FrameTiming,
    target: &FrameTiming,
    samples: &[GyroSample],
    true_offset_ms: f64,
) -> Shift {
    let config = MotionConfig::default().gyro;
    let geometry = geometry.with_clock_offset(ClockOffset::from_nanos((true_offset_ms * 1e6) as i64));
    let GyroPrediction::Ready(motion) = gyro::predict(&geometry, &config, reference, target, samples) else {
        panic!("эталон не посчитан")
    };
    let (x, y) = motion.transform.displacement_at(BufferPoint::new(500.0, 400.0));
    Shift { x, y }
}

fn scan(true_offset_ms: f64) -> ClockScanResult {
    let geometry = geometry();
    let config = MotionConfig::default().gyro;
    let samples = samples(true_offset_ms);
    let mut scanner = ClockScanner::new(&ClockScanRange {
        from_ms: -10.0,
        to_ms: 10.0,
        step_ms: 0.5,
    });
    for start_ms in (100..800).step_by(20) {
        let (reference, target) = (timing(start_ms), timing(start_ms + 20));
        let image_center = reference_shift(&geometry, &reference, &target, &samples, true_offset_ms);
        scanner.observe(&ScanObservation {
            geometry: &geometry,
            base_config: &config,
            reference: &reference,
            target: &target,
            samples: &samples,
            center: BufferPoint::new(500.0, 400.0),
            image_center,
        });
    }
    scanner.finish()
}

#[test]
fn the_scan_finds_the_baked_in_offset_and_not_zero() {
    for true_offset_ms in [3.0, -4.5] {
        let ClockScanResult::Estimated {
            best_offset_ms,
            median_residual_at_best_px,
            median_residual_at_zero_px,
            pairs_used,
            at_range_edge,
        } = scan(true_offset_ms)
        else {
            panic!("оценка должна состояться")
        };
        assert!(
            (best_offset_ms - true_offset_ms).abs() < 1e-9,
            "{best_offset_ms} против {true_offset_ms}"
        );
        assert!(median_residual_at_best_px < 1e-3, "{median_residual_at_best_px}");
        assert!(
            median_residual_at_zero_px > 0.05,
            "без поправки остаток обязан быть виден: {median_residual_at_zero_px}"
        );
        assert_eq!(pairs_used, 35);
        assert!(!at_range_edge);
    }
}

#[test]
fn an_offset_beyond_the_scan_range_is_flagged_as_range_edge() {
    let geometry = geometry();
    let config = MotionConfig::default().gyro;
    let samples = samples(8.0);
    let mut scanner = ClockScanner::new(&ClockScanRange {
        from_ms: -2.0,
        to_ms: 2.0,
        step_ms: 0.5,
    });
    for start_ms in (100..800).step_by(20) {
        let (reference, target) = (timing(start_ms), timing(start_ms + 20));
        scanner.observe(&ScanObservation {
            geometry: &geometry,
            base_config: &config,
            reference: &reference,
            target: &target,
            samples: &samples,
            center: BufferPoint::new(500.0, 400.0),
            image_center: reference_shift(&geometry, &reference, &target, &samples, 8.0),
        });
    }
    match scanner.finish() {
        ClockScanResult::Estimated {
            at_range_edge,
            best_offset_ms,
            ..
        } => {
            assert!(at_range_edge, "минимум у края диапазона: {best_offset_ms}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn pairs_the_gyro_cannot_cover_are_skipped_and_no_pairs_means_no_estimate() {
    let geometry = geometry();
    let config = MotionConfig::default().gyro;
    let mut scanner = ClockScanner::new(&ClockScanRange::default());
    let (reference, target) = (timing(100), timing(120));
    scanner.observe(&ScanObservation {
        geometry: &geometry,
        base_config: &config,
        reference: &reference,
        target: &target,
        samples: &[],
        center: BufferPoint::new(500.0, 400.0),
        image_center: Shift { x: 1.0, y: 1.0 },
    });
    match scanner.finish() {
        ClockScanResult::NotEstimated { reason } => assert!(reason.contains("ни одной пары"), "{reason}"),
        other => panic!("{other:?}"),
    }
}
