use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::AngularVelocity;

use super::*;

fn sample(time_ms: i64, x: f32) -> GyroSample {
    GyroSample {
        time: BoottimeNanos::from_nanos(time_ms * 1_000_000),
        velocity: AngularVelocity {
            x_rad_per_s: x,
            y_rad_per_s: 0.0,
            z_rad_per_s: 0.0,
        },
    }
}

#[test]
fn unsorted_input_is_sorted_and_between_is_inclusive() {
    let track = GyroTrack::new(vec![sample(30, 0.0), sample(10, 0.0), sample(20, 0.0), sample(40, 0.0)]);
    let picked: Vec<i64> = track
        .between(10e6, 30e6)
        .iter()
        .map(|sample| sample.time.as_nanos() / 1_000_000)
        .collect();
    assert_eq!(picked, vec![10, 20, 30]);
    assert!(track.between(100e6, 200e6).is_empty());
}

#[test]
fn constant_rotation_gives_matching_rms_peak_and_net_angle() {
    // 1 рад/с по оси x ровно 1 секунду (1001 показание с шагом 1 мс): итог ≈ 1 рад ≈ 57,3°.
    let track = GyroTrack::new((0..=1000).map(|ms| sample(ms, 1.0)).collect());
    let facts = track.motion_facts(0.0, 1e9);
    assert!((facts.rms_rad_per_s.unwrap() - 1.0).abs() < 1e-9);
    assert!((facts.peak_rad_per_s.unwrap() - 1.0).abs() < 1e-9);
    assert!(
        (facts.net_rotation_degrees.unwrap() - 57.2958).abs() < 0.01,
        "{facts:?}"
    );
}

#[test]
fn too_few_samples_mean_no_data() {
    let track = GyroTrack::new(vec![sample(0, 1.0)]);
    assert_eq!(track.motion_facts(0.0, 1e9).rms_rad_per_s, None);
}
