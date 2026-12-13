//! Долгая память стабилизатора числами: что попадает в снимок после настоящего прогона и как он
//! кодируется в слова и читается обратно (решение FR31).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    ALGORITHM_VERSION, HorizonLevelingCropPolicy, LONG_MEMORY_LAYOUT_VERSION, LONG_MEMORY_WORDS, StabilizerConfig,
    StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

use common::{GyroFeeder, HandheldShot, main_camera_geometry, synthesize_gyro};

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
        look_ahead_frames: 8,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

/// Рывок на `40°` за `0.1 с` на `1.0 с`: ограничитель набирает смещение, автозум поднимается.
fn flick_gyro() -> Vec<shell_contract::motion::GyroSample> {
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    synthesize_gyro(3_500_000_000, |t_s| {
        if (1.0..1.1).contains(&t_s) {
            [flick_rate, flick_rate, 0.0]
        } else {
            [0.0, 0.0, 0.0]
        }
    })
}

/// Прогоняет `frames` кадров и возвращает стабилизатор и последний выданный кадр.
fn run(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    frames: u64,
) -> (VideoStabilizer, Option<video_stabilization::StabilizedFrame>) {
    let mut stabilizer = VideoStabilizer::new(config);
    let mut feeder = GyroFeeder::new(shot.gyro);
    let mut last_frame = None;
    for frame_id in 0..frames {
        feeder.feed_until(&mut stabilizer, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
        let output = stabilizer.push_frame(
            shot.input_with_readout(frame_id, READOUT_SKEW_MS),
            Some(shot.gravity(frame_id)),
        );
        if let StabilizerOutput::Ready(frame) = output {
            last_frame = Some(frame);
        }
    }
    (stabilizer, last_frame)
}

fn shot(gyro: &[shell_contract::motion::GyroSample]) -> HandheldShot<'_> {
    HandheldShot {
        gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [0.0, 1.0, 0.0],
    }
}

#[test]
fn memory_layout_fits_the_agreed_size_and_a_fresh_stabilizer_has_neutral_words() {
    const { assert!(LONG_MEMORY_WORDS <= 32) };
    assert_eq!(LONG_MEMORY_LAYOUT_VERSION, 1);
    const { assert!(ALGORITHM_VERSION >= 1) };
    let stabilizer = VideoStabilizer::new(config(StabilizationMode::Action, HorizonBehavior::Disabled));
    let words = stabilizer.long_memory().to_words();
    assert_eq!(words.layout_version, LONG_MEMORY_LAYOUT_VERSION);
    assert!(words.words.iter().all(|word| word.is_finite()));
    // Свежий стабилизатор: смещений нет, автозум `1`, поза планировщика — тождественный кватернион.
    assert_eq!(&words.words[3..6], &[0.0, 0.0, 0.0]);
    assert_eq!(words.words[11], 1.0);
    assert_eq!(&words.words[27..31], &[1.0, 0.0, 0.0, 0.0]);
}

#[test]
fn memory_after_a_run_carries_exactly_what_the_last_frame_facts_report() {
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let (stabilizer, last_frame) = run(&shot, config(StabilizationMode::Action, HorizonBehavior::Disabled), 120);
    let frame = last_frame.expect("к 120-му кадру очередь выдаёт кадры");
    let memory = stabilizer.long_memory();

    // Ограничитель и автозум обновляются при выдаче кадра: память после вызова — те же числа, что в фактах
    // кадра, выданного этим вызовом.
    let [swing_x, swing_y, roll] = frame.facts.limiter_offsets_rad;
    assert_eq!(memory.limiter.swing_offset_rad, [swing_x, swing_y]);
    assert_eq!(memory.limiter.roll_offset_rad, roll);
    assert!(
        swing_x.hypot(swing_y) > 0.01,
        "рывок обязан оставить смещение ограничителя"
    );
    assert_eq!(memory.auto_zoom.current_zoom, frame.facts.auto_zoom);
    // Вертикаль известна и единична; планировщик помнит накопленную позу и время прошлого кадра.
    let up = memory
        .horizon
        .world_up_in_device
        .expect("вертикаль после 120 кадров с гравитацией");
    assert!((up.iter().map(|v| v * v).sum::<f64>().sqrt() - 1.0).abs() < 1e-9);
    let last_center_ns = shot
        .input_with_readout(119, READOUT_SKEW_MS)
        .timing
        .center_mid_exposure_nanos(shot.geometry.clock_offset());
    assert_eq!(memory.planner.last_time_ns, Some(last_center_ns.round() as i64));
    assert!(
        memory
            .planner
            .current_pose
            .angular_distance(video_stabilization::rotation::UnitQuat::IDENTITY)
            > 0.5
    );
    assert!(memory.to_words().words.iter().all(|word| word.is_finite()));
}

#[cfg(feature = "replay")]
mod words_roundtrip {
    use video_stabilization::bounds::AutoZoomMemory;
    use video_stabilization::bounds_limiter::{BoundsLimiterMemory, LimiterLastFrame};
    use video_stabilization::horizon::{HorizonEngagementMemory, HorizonTrackerMemory};
    use video_stabilization::ois::OisMemory;
    use video_stabilization::orientation::{OrientationLockMemory, OrientationMemory, UpTransitionMemory};
    use video_stabilization::rotation::UnitQuat;
    use video_stabilization::trajectory::PlannerMemory;
    use video_stabilization::{LongMemoryError, LongMemoryWords, StabilizerLongMemory, VideoOrientationHint};

    use super::*;

    /// Память, в которой заполнено всё опциональное; метки времени — больше `2^53` нс (≈ 104 суток), где
    /// одно слово `f64` на метку теряло бы биты.
    fn fully_populated_memory() -> StabilizerLongMemory {
        let base_ns: i64 = 40_000_000_000_000_000 + 123;
        let pose = UnitQuat::from_rotation_vector([0.3, -0.2, 0.1]);
        StabilizerLongMemory {
            limiter: BoundsLimiterMemory {
                swing_offset_rad: [0.012_345_678_9, -0.098_765_432_1],
                roll_offset_rad: 0.003_141_59,
                last_frame: Some(LimiterLastFrame {
                    virtual_pose_wxyz: pose.components(),
                    time_ns: base_ns - 133_333_337,
                }),
            },
            auto_zoom: AutoZoomMemory {
                current_zoom: 1.043_210_987_6,
                last_time_ns: Some(base_ns - 133_333_337),
            },
            horizon: HorizonTrackerMemory {
                world_up_in_device: Some([0.1, 0.9, (1.0_f64 - 0.01 - 0.81).sqrt()]),
                last_time_ns: Some(base_ns),
                last_gravity_sample_ns: Some(base_ns - 4_000_000),
            },
            horizon_engagement: HorizonEngagementMemory::Engaging {
                start_ns: base_ns - 250_000_000,
            },
            ois: OisMemory {
                estimated_lens_offset_rad: [0.004_5, -0.011_5],
                last_time_ns: Some(base_ns),
            },
            orientation: OrientationMemory {
                target: VideoOrientationHint::ReversePortrait270,
                target_rad: 3.0 * std::f64::consts::FRAC_PI_2 - std::f64::consts::TAU,
                transition: Some(UpTransitionMemory {
                    from_rad: 0.4,
                    start_ns: base_ns - 100_000_000,
                }),
                lock: OrientationLockMemory::FrozenForRecording,
                last_frame_ns: Some(base_ns - 133_333_337),
            },
            planner: PlannerMemory {
                current_pose: UnitQuat::from_rotation_vector([1.2, 0.7, -0.4]),
                last_time_ns: Some(base_ns),
            },
            last_frame_center_ns: Some(base_ns as f64 - 0.25),
        }
    }

    fn empty_memory() -> StabilizerLongMemory {
        VideoStabilizer::new(config(StabilizationMode::Action, HorizonBehavior::Disabled)).long_memory()
    }

    fn bits(words: &LongMemoryWords) -> Vec<u64> {
        words.words.iter().map(|word| word.to_bits()).collect()
    }

    #[test]
    fn words_come_back_as_the_same_memory_bit_for_bit() {
        let gyro = flick_gyro();
        let shot = shot(&gyro);
        let (real_run, _) = run(
            &shot,
            config(StabilizationMode::Horizon, HorizonBehavior::Leveling),
            120,
        );
        for (label, memory) in [
            ("всё заполнено, метки больше 2^53 нс", fully_populated_memory()),
            ("свежий стабилизатор", empty_memory()),
            ("после настоящего прогона", real_run.long_memory()),
        ] {
            let words = memory.to_words();
            let restored = StabilizerLongMemory::from_words(words.layout_version, &words.words).expect(label);
            assert_eq!(restored, memory, "{label}");
            assert_eq!(bits(&restored.to_words()), bits(&words), "{label}: биты слов");
        }
    }

    #[test]
    fn every_state_code_survives_the_roundtrip() {
        let engagements = [
            HorizonEngagementMemory::NoFramesYet,
            HorizonEngagementMemory::WithoutReference,
            HorizonEngagementMemory::Engaging {
                start_ns: fully_populated_memory().horizon.last_time_ns.expect("время") - 5_000,
            },
            HorizonEngagementMemory::Engaged,
        ];
        let quarters = [
            VideoOrientationHint::Landscape0,
            VideoOrientationHint::Portrait90,
            VideoOrientationHint::ReverseLandscape180,
            VideoOrientationHint::ReversePortrait270,
        ];
        for engagement in engagements {
            for quarter in quarters {
                for lock in [OrientationLockMemory::Live, OrientationLockMemory::FrozenForRecording] {
                    let mut memory = fully_populated_memory();
                    memory.horizon_engagement = engagement;
                    memory.orientation.target = quarter;
                    memory.orientation.lock = lock;
                    let words = memory.to_words();
                    let restored =
                        StabilizerLongMemory::from_words(words.layout_version, &words.words).expect("слова допустимы");
                    assert_eq!(restored, memory, "{engagement:?} {quarter:?} {lock:?}");
                }
            }
        }
    }

    #[test]
    fn unknown_layout_version_is_an_error() {
        let words = fully_populated_memory().to_words();
        let result = StabilizerLongMemory::from_words(LONG_MEMORY_LAYOUT_VERSION + 1, &words.words);
        assert_eq!(
            result,
            Err(LongMemoryError::UnsupportedLayoutVersion {
                found: LONG_MEMORY_LAYOUT_VERSION + 1,
                supported: LONG_MEMORY_LAYOUT_VERSION,
            })
        );
    }

    #[test]
    fn damaged_words_are_rejected_with_the_reason() {
        let good = fully_populated_memory().to_words();
        let read = |mutate: &dyn Fn(&mut [f64; LONG_MEMORY_WORDS])| {
            let mut words = good.words;
            mutate(&mut words);
            StabilizerLongMemory::from_words(LONG_MEMORY_LAYOUT_VERSION, &words)
        };

        assert_eq!(
            StabilizerLongMemory::from_words(LONG_MEMORY_LAYOUT_VERSION, &good.words[..LONG_MEMORY_WORDS - 1]),
            Err(LongMemoryError::WrongWordCount {
                found: LONG_MEMORY_WORDS - 1,
                expected: LONG_MEMORY_WORDS,
            })
        );
        assert_eq!(
            read(&|words| words[5] = f64::NAN),
            Err(LongMemoryError::NonFiniteWord { index: 5 })
        );
        assert_eq!(
            read(&|words| words[11] = f64::INFINITY),
            Err(LongMemoryError::NonFiniteWord { index: 11 })
        );
        // Неизвестный бит признаков и нецелое слово признаков.
        assert!(matches!(
            read(&|words| words[0] += 32768.0),
            Err(LongMemoryError::InvalidFlags { .. })
        ));
        assert!(matches!(
            read(&|words| words[0] += 0.5),
            Err(LongMemoryError::InvalidFlags { .. })
        ));
        assert!(matches!(
            read(&|words| words[0] = -1.0),
            Err(LongMemoryError::InvalidFlags { .. })
        ));
        // Метка времени не из целых наносекунд.
        assert_eq!(
            read(&|words| words[12] += 0.5),
            Err(LongMemoryError::InvalidTimeWord { index: 12 })
        );
        // Слово отсутствующего значения обязано быть нулём: сбросим признак «вертикаль есть» при ненулевых словах.
        assert_eq!(
            read(&|words| words[0] -= 4.0),
            Err(LongMemoryError::NonZeroAbsentWord { index: 13 })
        );
        // Поза — не единичный кватернион.
        let not_unit = read(&|words| words[27] = 2.0);
        assert_eq!(not_unit, Err(LongMemoryError::NotUnitQuaternion { index: 27 }));
        // Сообщение называет диапазон слов позы.
        assert!(not_unit.unwrap_err().to_string().contains("27..31"));
    }
}

#[cfg(feature = "replay")]
mod ois_restore {
    use video_stabilization::OisCompensationMode;

    use super::*;

    /// Восстановление памяти ПЕРЕД первым кадром повтора не стирает модель OIS: ключ потока в память не входит,
    /// и первый кадр иначе принят бы за «смену потока» со сбросом линзы.
    #[test]
    fn restored_ois_lens_offset_survives_the_first_frame_of_the_replay() {
        let jitter = 0.7_f64.to_radians();
        let omega = std::f64::consts::TAU * 6.0;
        let gyro = synthesize_gyro(3_500_000_000, |t_s| [jitter * omega * (omega * t_s).cos(), 0.0, 0.0]);
        let shot = HandheldShot {
            gyro: &gyro,
            geometry: main_camera_geometry(OpticalStabilization::ActiveUnreported),
            output_extent: PixelSize::new(3840, 2160),
            initial_up_in_device: [0.0, 1.0, 0.0],
        };
        let hybrid = StabilizerConfig::new(StabilizerConfigSpec {
            ois_mode: OisCompensationMode::HybridWithOis,
            ..config(StabilizationMode::Action, HorizonBehavior::Disabled).spec()
        })
        .expect("конфигурация");

        // Непрерывный прогон; память после кадра 100 и после кадра 101.
        let mut continuous = VideoStabilizer::new(hybrid);
        let mut feeder = GyroFeeder::new(&gyro);
        let mut memories = Vec::new();
        for frame_id in 0..=101 {
            feeder.feed_until(&mut continuous, shot.gyro_high_water_ns(frame_id, READOUT_SKEW_MS));
            continuous.push_frame(
                shot.input_with_readout(frame_id, READOUT_SKEW_MS),
                Some(shot.gravity(frame_id)),
            );
            memories.push(continuous.long_memory());
        }
        let lens_before = memories[100].ois.estimated_lens_offset_rad;
        assert!(
            lens_before[1].abs() > 1e-3,
            "дрожь обязана увести линзу от центра: {lens_before:?}"
        );

        // Повтор: память после кадра 100 возвращается до кадра 101.
        let mut replay = VideoStabilizer::new(hybrid);
        let mut replay_feeder = GyroFeeder::starting_at(
            &gyro,
            shot.input_with_readout(100, READOUT_SKEW_MS)
                .timing
                .exposure_start()
                .as_nanos()
                - 1_000_000_000,
        );
        replay_feeder.feed_until(&mut replay, shot.gyro_high_water_ns(100, READOUT_SKEW_MS));
        replay.restore_long_memory(&memories[100]);
        replay_feeder.feed_until(&mut replay, shot.gyro_high_water_ns(101, READOUT_SKEW_MS));
        replay.push_frame(shot.input_with_readout(101, READOUT_SKEW_MS), Some(shot.gravity(101)));
        assert_eq!(replay.long_memory().ois, memories[101].ois);

        // Контроль: без восстановления первый кадр начинает линзу с центра и память другая.
        let mut cold = VideoStabilizer::new(hybrid);
        let mut cold_feeder = GyroFeeder::starting_at(
            &gyro,
            shot.input_with_readout(100, READOUT_SKEW_MS)
                .timing
                .exposure_start()
                .as_nanos()
                - 1_000_000_000,
        );
        cold_feeder.feed_until(&mut cold, shot.gyro_high_water_ns(101, READOUT_SKEW_MS));
        cold.push_frame(shot.input_with_readout(101, READOUT_SKEW_MS), Some(shot.gravity(101)));
        assert_ne!(cold.long_memory().ois, memories[101].ois);
    }
}
