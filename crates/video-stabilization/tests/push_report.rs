//! Отчёт о подаче кадра ([`PushReport`]) на полном стабилизаторе: покрытие гироскопом, измеренное движение,
//! исход гравитации. Ожидания считаются независимо от стабилизатора — по самому синтетическому гироскопу и
//! по таймингу кадров.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::{GyroUnavailable, OpticalStabilization};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravityVector};
use shell_contract::motion::GyroSample;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    GravityGate, GyroCoverage, HorizonLevelingCropPolicy, StabilizationDegradedReason, StabilizerConfig,
    StabilizerConfigSpec, StabilizerOutput, VideoStabilizer, device_quat_to_camera,
};

use common::{
    FRAME_DT_NS, GYRO_DT_NS, GyroFeeder, HandheldShot, integrate_device_pose_at, main_camera_geometry, synthesize_gyro,
};

const LOOK_AHEAD_FRAMES: usize = 8;
const READOUT_SKEW_MS: u64 = 8;

fn config(mode: StabilizationMode, behavior: HorizonBehavior) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response: PanResponseCurve::LockedHold,
        },
        horizon_behavior: behavior,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

fn shot(gyro: &[GyroSample]) -> HandheldShot<'_> {
    HandheldShot {
        gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [0.0, 1.0, 0.0],
    }
}

/// Подаёт кадры `0..frames` по одному, как продукт; возвращает отчёты подачи и все выданные выходы.
fn push_frames(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    frames: u64,
) -> (Vec<video_stabilization::PushReport>, Vec<StabilizerOutput>) {
    let mut stabilizer = VideoStabilizer::new(config);
    let mut feeder = GyroFeeder::new(shot.gyro);
    let mut reports = Vec::new();
    let mut outputs = Vec::new();
    for frame_id in 0..frames {
        feeder.feed_until(&mut stabilizer, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
        outputs.push(stabilizer.push_frame(
            shot.input_with_readout(frame_id, READOUT_SKEW_MS),
            Some(shot.gravity(frame_id)),
        ));
        reports.push(stabilizer.last_push_report().expect("отчёт после подачи кадра"));
    }
    (reports, outputs)
}

/// Центр экспозиции кадра в часах гироскопа, нс.
fn center_ns(shot: &HandheldShot<'_>, frame_id: u64) -> f64 {
    shot.input_with_readout(frame_id, READOUT_SKEW_MS)
        .timing
        .center_mid_exposure_nanos(shot.geometry.clock_offset())
}

#[test]
fn report_of_a_steady_pan_matches_the_gyro_that_was_fed() {
    // Равномерный поворот корпуса вокруг оси устройства `x` со скоростью 0.3 рад/с.
    let rate_rad_s = 0.3;
    let gyro = synthesize_gyro(1_500_000_000, |_| [rate_rad_s, 0.0, 0.0]);
    let shot = shot(&gyro);
    let (reports, _) = push_frames(&shot, config(StabilizationMode::Action, HorizonBehavior::Disabled), 40);

    let frame_id = 30_u64;
    let report = reports[frame_id as usize];
    assert_eq!(report.coverage, GyroCoverage::Ok);

    // Интервал проверки: от наименьшего из (первая строка, последняя строка, центр прошлого кадра) до наибольшего.
    let input = shot.input_with_readout(frame_id, READOUT_SKEW_MS);
    let clock = shot.geometry.clock_offset();
    let first_row = input.timing.row_mid_exposure_nanos(0.0, clock);
    let last_row = input
        .timing
        .row_mid_exposure_nanos(f64::from(input.timing.rows() - 1), clock);
    let previous_center = center_ns(&shot, frame_id - 1);
    let expected_from = first_row.min(last_row).min(previous_center).round() as i64;
    let expected_to = first_row.max(last_row).max(previous_center).round() as i64;
    assert_eq!(
        (report.window_from_ns, report.window_to_ns),
        (expected_from, expected_to)
    );

    // Отсчёты внутри интервала: считаем по самому синтетическому гироскопу.
    let inside: Vec<i64> = gyro
        .iter()
        .map(|sample| sample.time.as_nanos())
        .filter(|time| (expected_from..=expected_to).contains(time))
        .collect();
    assert_eq!(report.gyro_window.samples as usize, inside.len());
    assert_eq!(report.gyro_window.first_ns, inside.first().copied());
    assert_eq!(report.gyro_window.last_ns, inside.last().copied());
    assert_eq!(report.gyro_window.max_spacing_ns, Some(GYRO_DT_NS));

    // Измеренный поворот: независимая интеграция того же гироскопа между центрами кадров.
    let pose_before = integrate_device_pose_at(&gyro, previous_center);
    let pose_after = integrate_device_pose_at(&gyro, center_ns(&shot, frame_id));
    let step_in_camera_axes = device_quat_to_camera(pose_before.inverse().then(pose_after), shot.geometry.gyro_axes());
    let expected_step = step_in_camera_axes.to_rotation_vector();
    for axis in 0..3 {
        assert!(
            (report.step_rotation_rad()[axis] - expected_step[axis]).abs() < 1e-7,
            "ось {axis}: отчёт {:?}, ожидалось {expected_step:?}",
            report.step_rotation_rad()
        );
    }
    // Скорость на кадр: `0.3 рад/с · 16.67 мс = 5 мрад` — не ноль и не мусор.
    let step_norm = report.step_rotation_rad().iter().map(|v| v * v).sum::<f64>().sqrt();
    assert!(
        (step_norm - rate_rad_s * FRAME_DT_NS as f64 / 1e9).abs() < 1e-7,
        "{step_norm}"
    );
    assert_eq!(report.step_dt_ns, FRAME_DT_NS);
}

#[test]
fn hole_in_the_gyro_is_reported_with_its_bounds_and_degrades_the_same_frames() {
    // Дыра в 60 мс: показаний нет между 800 мс и 860 мс времени гироскопа.
    let hole_from_ns = 800_000_000;
    let hole_to_ns = 860_000_000;
    let gyro: Vec<GyroSample> = synthesize_gyro(1_500_000_000, |_| [0.2, 0.0, 0.0])
        .into_iter()
        .filter(|sample| !(hole_from_ns + 1..hole_to_ns).contains(&sample.time.as_nanos()))
        .collect();
    let shot = shot(&gyro);
    let (reports, outputs) = push_frames(&shot, config(StabilizationMode::Action, HorizonBehavior::Disabled), 60);

    let expected_gap = GyroCoverage::Gap {
        from_ns: hole_from_ns,
        to_ns: hole_to_ns,
    };
    let frames_with_gap: Vec<u64> = reports
        .iter()
        .enumerate()
        .filter(|(_, report)| matches!(report.coverage, GyroCoverage::Gap { .. }))
        .map(|(frame_id, _)| frame_id as u64)
        .collect();
    assert!(!frames_with_gap.is_empty(), "дыра обязана быть замечена");
    for &frame_id in &frames_with_gap {
        assert_eq!(
            reports[frame_id as usize].coverage, expected_gap,
            "кадр {frame_id}: границы дыры"
        );
        // Движение при дыре не подделывается.
        assert_eq!(reports[frame_id as usize].step_rotation_rad(), [0.0; 3]);
    }
    // Кадры вне дыры покрыты.
    assert!(
        reports
            .iter()
            .enumerate()
            .filter(|(frame_id, _)| !frames_with_gap.contains(&(*frame_id as u64)))
            .all(|(_, report)| report.coverage == GyroCoverage::Ok)
    );

    // На выходе деградированы ровно те кадры, у которых подача нашла дыру; остальные готовы. Деградированный
    // кадр несёт ту же дыру и честные факты «ничего не применено».
    let mut degraded_count = 0;
    for output in &outputs {
        let Some(frame) = output.frame() else { continue };
        let has_gap = frames_with_gap.contains(&frame.frame_id);
        match output {
            StabilizerOutput::Degraded {
                reason: StabilizationDegradedReason::GyroUnavailable(unavailable),
                ..
            } => {
                degraded_count += 1;
                assert!(has_gap, "кадр {} деградирован без дыры", frame.frame_id);
                assert_eq!(
                    *unavailable,
                    GyroUnavailable::Gap {
                        missing_from: BoottimeNanos::from_nanos(hole_from_ns),
                        missing_to: BoottimeNanos::from_nanos(hole_to_ns),
                    },
                    "кадр {}",
                    frame.frame_id
                );
                assert!(
                    frame.grid_shift_max_px() < 0.01,
                    "тождественная сетка не сдвигает выборку"
                );
                assert_eq!(frame.facts.correction_rad(), [0.0; 3]);
                assert!(!frame.facts.clamped);
                assert_eq!(frame.facts.grid_source, video_stabilization::GridSource::Unsolved);
            }
            StabilizerOutput::Ready(_) => assert!(!has_gap, "кадр {} с дырой выдан как готовый", frame.frame_id),
            other => panic!("неожиданный выход {other:?}"),
        }
    }
    assert!(
        degraded_count > 0,
        "до конца подачи не вышел ни один деградированный кадр"
    );
}

#[test]
fn silent_gyro_is_reported_as_no_samples() {
    let shot_gyro: Vec<GyroSample> = Vec::new();
    let shot = shot(&shot_gyro);
    let (reports, outputs) = push_frames(&shot, config(StabilizationMode::Action, HorizonBehavior::Disabled), 12);
    assert!(reports.iter().all(|report| report.coverage == GyroCoverage::NoSamples));
    assert!(reports.iter().all(|report| report.gyro_window.samples == 0));
    assert!(reports.iter().all(|report| report.gyro_window.first_ns.is_none()));
    assert!(reports.iter().all(|report| report.gyro_window.max_spacing_ns.is_none()));
    let degraded: Vec<_> = outputs
        .iter()
        .filter(|output| {
            matches!(
                output,
                StabilizerOutput::Degraded {
                    reason: StabilizationDegradedReason::GyroUnavailable(GyroUnavailable::NoSamples),
                    ..
                }
            )
        })
        .collect();
    assert_eq!(degraded.len(), 12 - LOOK_AHEAD_FRAMES);
}

/// Подаёт один кадр с заданной гравитацией и возвращает отчёт.
fn gravity_gate_for(
    mode: StabilizationMode,
    behavior: HorizonBehavior,
    gravity: impl Fn(&HandheldShot<'_>) -> Option<GravitySample>,
) -> video_stabilization::PushReport {
    let gyro = synthesize_gyro(500_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let mut stabilizer = VideoStabilizer::new(config(mode, behavior));
    stabilizer.ingest_gyro_samples(&gyro);
    stabilizer.push_frame(shot.input_with_readout(10, READOUT_SKEW_MS), gravity(&shot));
    stabilizer.last_push_report().expect("отчёт")
}

#[test]
fn gravity_gate_names_what_happened_to_the_sample() {
    let leveling = (StabilizationMode::Horizon, HorizonBehavior::Leveling);
    let sample_at = |shot: &HandheldShot<'_>, age_ns: i64, magnitude: f32| GravitySample {
        time: BoottimeNanos::from_nanos(center_ns(shot, 10).round() as i64 - age_ns),
        vector: GravityVector {
            x: 0.0,
            y: magnitude,
            z: 0.0,
        },
    };

    let used = gravity_gate_for(leveling.0, leveling.1, |shot| Some(sample_at(shot, 4_000_000, 9.81)));
    assert_eq!(used.gravity, GravityGate::Used);
    assert_eq!(used.gravity_age_ns, Some(4_000_000));

    let stale = gravity_gate_for(leveling.0, leveling.1, |shot| {
        Some(sample_at(shot, 1_000_000_000, 9.81))
    });
    assert_eq!(stale.gravity, GravityGate::Stale);
    assert_eq!(stale.gravity_age_ns, Some(1_000_000_000));

    let jolted = gravity_gate_for(leveling.0, leveling.1, |shot| Some(sample_at(shot, 0, 20.0)));
    assert_eq!(jolted.gravity, GravityGate::BadMagnitude);

    let absent = gravity_gate_for(leveling.0, leveling.1, |_| None);
    assert_eq!(absent.gravity, GravityGate::Absent);
    assert_eq!(absent.gravity_age_ns, None);

    // Без горизонта показание стабилизатору не нужно, какое бы оно ни было.
    let not_needed = gravity_gate_for(StabilizationMode::Action, HorizonBehavior::Disabled, |shot| {
        Some(sample_at(shot, 0, 9.81))
    });
    assert_eq!(not_needed.gravity, GravityGate::NotNeeded);
}

#[test]
fn push_report_is_absent_before_the_first_frame_and_cleared_by_reset() {
    let gyro = synthesize_gyro(500_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let mut stabilizer = VideoStabilizer::new(config(StabilizationMode::Action, HorizonBehavior::Disabled));
    assert_eq!(stabilizer.last_push_report(), None);
    stabilizer.ingest_gyro_samples(&gyro);
    stabilizer.push_frame(shot.input_with_readout(10, READOUT_SKEW_MS), None);
    assert!(stabilizer.last_push_report().is_some());
    stabilizer.reset();
    assert_eq!(stabilizer.last_push_report(), None);
}

#[test]
fn off_mode_frames_also_get_a_push_report() {
    let gyro = synthesize_gyro(500_000_000, |_| [0.2, 0.0, 0.0]);
    let shot = shot(&gyro);
    let mut stabilizer = VideoStabilizer::new(config(StabilizationMode::Off, HorizonBehavior::Disabled));
    stabilizer.ingest_gyro_samples(&gyro);
    stabilizer.push_frame(shot.input_with_readout(10, READOUT_SKEW_MS), None);
    stabilizer.push_frame(shot.input_with_readout(11, READOUT_SKEW_MS), None);
    let report = stabilizer.last_push_report().expect("отчёт Off-кадра");
    assert_eq!(report.coverage, GyroCoverage::Ok);
    assert_eq!(report.step_dt_ns, FRAME_DT_NS);
    let step_norm = report.step_rotation_rad().iter().map(|v| v * v).sum::<f64>().sqrt();
    assert!((step_norm - 0.2 * FRAME_DT_NS as f64 / 1e9).abs() < 1e-6, "{step_norm}");
    assert_eq!(report.gravity, GravityGate::NotNeeded);
}

#[test]
fn step_rotation_is_the_same_bit_for_bit_in_off_and_stabilizing_modes() {
    // Режим `Off` отдаёт шаг через осевой пересчёт устройства в камеру по запросу, стабилизирующий режим — из
    // кватерниона камеры: на одинаковых входах числа обязаны совпасть до бита.
    let gyro = synthesize_gyro(1_000_000_000, |t_s| {
        [0.4 * (t_s * 9.0).sin(), 0.3, -0.2 * (t_s * 5.0).cos()]
    });
    let shot = shot(&gyro);
    let steps = |mode| {
        let mut stabilizer = VideoStabilizer::new(config(mode, HorizonBehavior::Disabled));
        stabilizer.ingest_gyro_samples(&gyro);
        (10..16)
            .map(|frame_id| {
                stabilizer.push_frame(shot.input_with_readout(frame_id, READOUT_SKEW_MS), None);
                stabilizer
                    .last_push_report()
                    .expect("отчёт")
                    .step_rotation_rad()
                    .map(f64::to_bits)
            })
            .collect::<Vec<_>>()
    };
    let off = steps(StabilizationMode::Off);
    let action = steps(StabilizationMode::Action);
    assert_eq!(off[1..], action[1..]);
    assert!(
        off[1..].iter().all(|bits| bits.iter().any(|b| *b != 0)),
        "шаги не нулевые"
    );
}
