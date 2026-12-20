//! Тесты «здоровья» стабилизатора: отказы запуска датчиков, кадры без метаданных, счётчики пределов.
//!
//! Проверяются наблюдаемые исходы: состояние в диагностике, счётчики и сама сетка варпа, а не вызовы.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]

use std::num::NonZeroUsize;
use std::sync::atomic::AtomicU64;

use shell_contract::gravity::{GravitySlot, GravitySubscription, GravityVector};
use shell_contract::motion::{AngularVelocity, GyroRequest, GyroSample, OrientationSubscription, SensorSourceError};

use super::tests::{TrackedLease, chain_spec_for, meta_at};
use super::*;
use crate::viewfinder::stabilizer_health::SensorUnavailableReason;
use video_stabilization::HorizonLevelingCropPolicy;

/// Подставной источник датчиков: исход каждого запуска задаётся тестом.
struct FakeMotionSource {
    gyro_fails_with: Option<SensorSourceError>,
    gravity: Result<Arc<GravitySlot>, SensorSourceError>,
}

impl MotionSource for FakeMotionSource {
    fn start_gyro(&self, _request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        match &self.gyro_fails_with {
            Some(error) => Err(error.clone()),
            None => Ok(GyroSubscription::new(
                Arc::new(MotionRing::new(NonZeroUsize::new(256).unwrap())),
                Box::new(()),
            )),
        }
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        self.gravity
            .clone()
            .map(|slot| GravitySubscription::new(slot, Box::new(())))
    }
}

fn working_source(slot: &Arc<GravitySlot>) -> Arc<dyn MotionSource> {
    Arc::new(FakeMotionSource {
        gyro_fails_with: None,
        gravity: Ok(Arc::clone(slot)),
    })
}

fn failing_source() -> Arc<dyn MotionSource> {
    Arc::new(FakeMotionSource {
        gyro_fails_with: Some(SensorSourceError::PlatformFailure {
            sensor: "gyro",
            reason: "HAL упал".to_owned(),
        }),
        gravity: Err(SensorSourceError::SensorAbsent { sensor: "gravity" }),
    })
}

fn action_config() -> VideoStabilizationAttachConfig {
    VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 3,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
        ..Default::default()
    }
}

fn horizon_config() -> VideoStabilizationAttachConfig {
    VideoStabilizationAttachConfig {
        mode: StabilizationMode::Horizon,
        horizon_behavior: HorizonBehavior::Leveling,
        ..action_config()
    }
}

fn core_with(
    config: VideoStabilizationAttachConfig,
    source: Option<Arc<dyn MotionSource>>,
) -> StabilizerCore<TrackedLease> {
    StabilizerCore::<TrackedLease>::new(
        config,
        chain_spec_for(&config),
        source,
        None,
        None,
        ActiveWarpGridSlot::default(),
    )
    .unwrap()
}

fn lease(seq: u64) -> TrackedLease {
    TrackedLease {
        frame_seq: seq,
        rendered: Arc::new(AtomicU64::new(0)),
        released_unused: Arc::new(AtomicU64::new(0)),
        finished: false,
    }
}

/// Гироскоп 400 Гц с заметной качкой по всем осям: перекос затвора и выдержка заметно двигают сетку.
fn shaking_gyro(samples: i64) -> Vec<GyroSample> {
    (0..samples)
        .map(|i| {
            let seconds = (i as f32) * 0.0025;
            let phase = seconds * std::f32::consts::TAU * 3.0;
            GyroSample {
                time: BoottimeNanos::from_nanos(i * 2_500_000),
                velocity: AngularVelocity {
                    x_rad_per_s: 1.2 * phase.sin(),
                    y_rad_per_s: 0.9 * (phase * 1.3).cos(),
                    z_rad_per_s: 0.4 * phase.sin(),
                },
            }
        })
        .collect()
}

/// Подаёт кадры и возвращает узлы сетки каждого выданного кадра по его номеру.
fn run_frames(
    core: &mut StabilizerCore<TrackedLease>,
    metas: &[StabilizerFrameMeta],
) -> std::collections::BTreeMap<u64, Vec<[f32; 2]>> {
    let mut grids = std::collections::BTreeMap::new();
    for (seq, meta) in metas.iter().enumerate() {
        if let StabilizeIngest::Ready { lease, warp_grid, .. } = core.ingest_frame(lease(seq as u64), meta, None) {
            grids.insert(lease.frame_seq, warp_grid.unwrap().nodes_valid_uv().to_vec());
            lease.finish_render();
        }
    }
    grids
}

fn meta_with_timing(ts_ns: i64, exposure_ms: Option<u64>, readout_ms: Option<u64>) -> StabilizerFrameMeta {
    StabilizerFrameMeta {
        exposure: exposure_ms.map(Duration::from_millis),
        readout_skew: readout_ms.map(Duration::from_millis),
        ..meta_at(ts_ns)
    }
}

fn frame_ts(seq: i64) -> i64 {
    (seq + 1) * 16_666_667
}

#[test]
fn failed_gyro_and_gravity_start_are_reported_instead_of_vanishing() {
    let core = core_with(horizon_config(), Some(failing_source()));
    let health = core.diagnostics().health;
    assert_eq!(
        health.gyro_start(),
        SensorStartState::Unavailable(SensorUnavailableReason::PlatformFailure)
    );
    assert_eq!(
        health.gravity_start(),
        SensorStartState::Unavailable(SensorUnavailableReason::SensorAbsent)
    );
    assert!(health.gyro_not_started());
    assert!(health.gravity_not_started());
    assert_eq!(health.gyro_start_failures(), 1);
}

#[test]
fn missing_motion_source_is_reported_as_such() {
    let core = core_with(action_config(), None);
    let health = core.diagnostics().health;
    assert_eq!(
        health.gyro_start(),
        SensorStartState::Unavailable(SensorUnavailableReason::NoMotionSource)
    );
}

#[test]
fn gravity_is_not_reported_missing_when_the_mode_never_asked_for_it() {
    let source: Arc<dyn MotionSource> = Arc::new(FakeMotionSource {
        gyro_fails_with: None,
        gravity: Err(SensorSourceError::SensorAbsent { sensor: "gravity" }),
    });
    let core = core_with(action_config(), Some(source));
    let health = core.diagnostics().health;
    assert_eq!(health.gravity_start(), SensorStartState::NotRequested);
    assert!(
        !health.gravity_not_started(),
        "Standard/Action без горизонта гравитацию не просят"
    );
    assert_eq!(health.gyro_start(), SensorStartState::Started);
}

#[test]
fn off_mode_requests_no_sensors_at_all() {
    let slot = Arc::new(GravitySlot::new());
    let config = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Off,
        ..action_config()
    };
    let core = core_with(config, Some(working_source(&slot)));
    let health = core.diagnostics().health;
    assert_eq!(health.gyro_start(), SensorStartState::NotRequested);
    assert_eq!(health.gravity_start(), SensorStartState::NotRequested);
}

#[test]
fn gyro_resync_retry_counts_every_failed_attempt_and_recovers_to_started() {
    let mut core = core_with(action_config(), Some(failing_source()));
    core.sync_gyro_ring(None);
    core.sync_gyro_ring(None);
    assert_eq!(
        core.diagnostics().health.gyro_start_failures(),
        3,
        "старт + две повторные попытки"
    );

    let shared = Arc::new(MotionRing::new(NonZeroUsize::new(16).unwrap()));
    core.sync_gyro_ring(Some(shared));
    assert_eq!(
        core.diagnostics().health.gyro_start(),
        SensorStartState::SharedWithDenoise
    );
    assert!(!core.diagnostics().health.gyro_not_started());
}

#[test]
fn frames_without_gravity_are_counted_until_the_first_sample_arrives() {
    let slot = Arc::new(GravitySlot::new());
    let mut core = core_with(horizon_config(), Some(working_source(&slot)));
    core.ingest_gyro_samples_for_test(&shaking_gyro(160));
    let metas: Vec<_> = (0..3).map(|seq| meta_at(frame_ts(seq))).collect();
    run_frames(&mut core, &metas);
    assert_eq!(core.diagnostics().health.frames_without_vertical_reference(), 3);

    slot.publish(shell_contract::gravity::GravitySample {
        time: BoottimeNanos::from_nanos(0),
        vector: GravityVector {
            x: 0.0,
            y: 9.81,
            z: 0.0,
        },
    });
    run_frames(&mut core, &[meta_at(frame_ts(3))]);
    assert_eq!(
        core.diagnostics().health.frames_without_vertical_reference(),
        3,
        "после первого показания кадры больше не считаются"
    );
}

#[test]
fn standard_mode_never_counts_frames_without_vertical_reference() {
    let mut core = core_with(action_config(), None);
    run_frames(&mut core, &[meta_at(frame_ts(0)), meta_at(frame_ts(1))]);
    assert_eq!(core.diagnostics().health.frames_without_vertical_reference(), 0);
}

#[test]
fn heavily_tilted_horizon_clamps_the_grid_and_is_counted_at_the_bounds_limit() {
    let slot = Arc::new(GravitySlot::new());
    // Телефон наклонён на ~80° вокруг оптической оси: коррекция горизонта 4K Leveling упирается в предел.
    slot.publish(shell_contract::gravity::GravitySample {
        time: BoottimeNanos::from_nanos(0),
        vector: GravityVector {
            x: 9.66,
            y: 1.70,
            z: 0.0,
        },
    });
    let mut core = core_with(horizon_config(), Some(working_source(&slot)));
    core.ingest_gyro_samples_for_test(&shaking_gyro(160));
    let metas: Vec<_> = (0..8).map(|seq| meta_at(frame_ts(seq))).collect();
    run_frames(&mut core, &metas);
    assert!(
        core.diagnostics().health.frames_at_bounds_limit() > 0,
        "сильный крен должен упереться в предел и попасть в счётчик"
    );
    assert!(
        core.diagnostics().health.frames_at_horizon_limit() > 0,
        "сильный крен упирает выравнивание горизонта в предел угла: это отдельный счётчик"
    );

    let mut level_core = core_with(action_config(), None);
    level_core.ingest_gyro_samples_for_test(&shaking_gyro(160));
    run_frames(&mut level_core, &metas);
    assert_eq!(
        level_core.diagnostics().health.frames_at_bounds_limit(),
        0,
        "без крена предел не достигнут"
    );
    assert_eq!(
        level_core.diagnostics().health.frames_at_horizon_limit(),
        0,
        "без крена предел горизонта не достигнут"
    );
}

#[test]
fn frame_without_capture_metadata_is_warped_with_the_previous_frames_exposure_and_readout() {
    let metas_with = |gap: StabilizerFrameMeta| -> Vec<StabilizerFrameMeta> {
        (0..10)
            .map(|seq| {
                if seq == 5 {
                    StabilizerFrameMeta {
                        sensor_timestamp: meta_at(frame_ts(seq)).sensor_timestamp,
                        ..gap.clone()
                    }
                } else {
                    meta_with_timing(frame_ts(seq), Some(4), Some(12))
                }
            })
            .collect()
    };
    let run = |gap: StabilizerFrameMeta| {
        let mut core = core_with(action_config(), None);
        core.ingest_gyro_samples_for_test(&shaking_gyro(200));
        let grids = run_frames(&mut core, &metas_with(gap));
        (grids, core.diagnostics().health)
    };

    // Эталон: кадр 5 с теми же настоящими значениями, что и у соседей.
    let (reference, reference_health) = run(meta_with_timing(0, Some(4), Some(12)));
    // Проверяемый: у кадра 5 паспорта нет вовсе.
    let (with_gap, gap_health) = run(meta_with_timing(0, None, None));
    // Прежнее поведение: подстановка 8 мс и нулевого перекоса.
    let (old_behaviour, _) = run(meta_with_timing(0, Some(8), Some(0)));

    assert_eq!(reference_health.frames_with_fallback_metadata(), 0);
    assert_eq!(gap_health.frames_with_fallback_metadata(), 1);
    assert_eq!(
        with_gap[&5], reference[&5],
        "кадр без метаданных должен считаться с последней известной выдержкой и перекосом потока"
    );
    assert_ne!(
        old_behaviour[&5], reference[&5],
        "контроль чувствительности: прежняя подстановка (8 мс, нулевой перекос) давала другую сетку"
    );
}

#[test]
fn timing_memory_falls_back_per_field_and_is_scoped_to_one_stream() {
    let mut memory = StreamTimingMemory::default();
    let known = memory.resolve(&meta_with_timing(1, Some(4), Some(12)), IngestEpoch(1));
    assert!(!known.used_fallback);

    let only_exposure_missing = memory.resolve(&meta_with_timing(2, None, Some(10)), IngestEpoch(1));
    assert_eq!(only_exposure_missing.exposure, Duration::from_millis(4));
    assert_eq!(only_exposure_missing.readout_skew, Duration::from_millis(10));
    assert!(only_exposure_missing.used_fallback);

    // Выдержка из прошлого кадра не должна «утекать» в другой поток (другая камера).
    let other_camera = StabilizerFrameMeta {
        camera: CameraId::new("0").expect("cam0"),
        ..meta_with_timing(3, None, None)
    };
    let fresh_stream = memory.resolve(&other_camera, IngestEpoch(1));
    assert_eq!(
        fresh_stream.exposure,
        Duration::from_millis(8),
        "истории нет: прежняя выдержка по умолчанию"
    );
    assert_eq!(fresh_stream.readout_skew, Duration::ZERO);
    assert!(fresh_stream.used_fallback);

    // Новая эпоха приёма той же камеры — тоже новый поток.
    let next_epoch = meta_with_timing(4, None, None);
    assert_eq!(memory.resolve(&next_epoch, IngestEpoch(2)).readout_skew, Duration::ZERO);
}

#[test]
fn nominal_stream_readout_is_used_only_until_a_real_readout_is_seen() {
    let mut memory = StreamTimingMemory::default();
    let first = StabilizerFrameMeta {
        nominal_readout: Some(Duration::from_millis(14)),
        ..meta_with_timing(1, None, None)
    };
    assert_eq!(
        memory.resolve(&first, IngestEpoch(1)).readout_skew,
        Duration::from_millis(14)
    );
    memory.resolve(&meta_with_timing(2, Some(4), Some(12)), IngestEpoch(1));
    assert_eq!(
        memory.resolve(&first, IngestEpoch(1)).readout_skew,
        Duration::from_millis(12)
    );
}
