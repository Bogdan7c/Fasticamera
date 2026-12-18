//! Датчики, звук, сбросы памяти и части настроек в сцене: что приложение отдаёт, то и лежит в каталоге.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use common::sensors::{descriptor, gyro_at, raw_description};
use common::*;
use raw_series::scene::{
    AudioFormat, AudioGap, AudioGapCause, AudioLine, AudioTimeSource, ConfigPart, KeptReason, MemoryKept, MemoryOwner,
    MemoryReset, SceneFrameRef, SceneStream, SensorKind, SensorLine, SensorReporting,
};
use raw_series_recorder::{AudioBlockInput, AudioPushOutcome, SensorFeed, StopReason};
use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravitySlot, GravityVector};
use shell_contract::motion::MotionRing;
use shell_contract::raw_sensor::{RawSensorKind, RawSensorSample, RawSensorSubscription};
use shell_contract::sensor_ring::SampleRing;

#[test]
fn sensors_of_every_kind_land_in_their_files_from_a_little_before_the_first_frame() {
    let ring_capacity = NonZeroUsize::new(4_000).unwrap();
    let gyro_ring = Arc::new(MotionRing::new(ring_capacity));
    let gravity_slot = Arc::new(GravitySlot::with_history_capacity(ring_capacity));
    let light_ring = Arc::new(SampleRing::<RawSensorSample>::new(ring_capacity));
    let light = RawSensorSubscription::new(
        Arc::clone(&light_ring),
        raw_description(
            RawSensorKind::Vendor {
                string_type: "qti.light".to_owned(),
            },
            "light",
        ),
        Box::new(()),
    );
    let setup = SceneSetup {
        sensors: vec![
            SensorFeed::gyroscope(Arc::clone(&gyro_ring), descriptor(SensorKind::Gyroscope, "gyro", 3)).unwrap(),
            SensorFeed::gravity(Arc::clone(&gravity_slot), descriptor(SensorKind::Gravity, "gravity", 3)).unwrap(),
            SensorFeed::raw(light),
        ],
        config_snapshots: vec![white_snapshot()],
        ..SceneSetup::default()
    };
    let rig = SceneRig::new("sensors");
    let run = rig.prepare("scene-sensors", setup).expect("сцена готовится");
    let boundary = rig.start_recording(&run, 2);
    let first_frame = rig.main.timestamp_of(boundary.0).as_nanos();

    // Показания идут с запасом до первого кадра сцены и дальше, 400 Гц гироскоп, 50 Гц гравитация, свет редко.
    let gyro_start = first_frame - 200_000_000;
    let gyro_times: Vec<i64> = (0..)
        .map(|step| gyro_start + step * 2_500_000)
        .take_while(|time| *time < first_frame + 150_000_000)
        .collect();
    for time in &gyro_times {
        gyro_ring.push(gyro_at(*time));
    }
    for step in 0..14 {
        gravity_slot.publish(GravitySample {
            time: BoottimeNanos::from_nanos(first_frame - 100_000_000 + step * 20_000_000),
            vector: GravityVector {
                x: 0.0,
                y: 9.8,
                z: step as f32,
            },
        });
    }
    light_ring.push(RawSensorSample::from_values(
        BoottimeNanos::from_nanos(first_frame + 10_000_000),
        &[120.0; 16],
    ));
    rig.main.offer_settled(2 + 6);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    finished.assert_verifies();
    let reader = finished.reader();
    let sensors = reader.sensors();
    let kinds: Vec<SensorKind> = sensors.iter().map(|(_, sensor)| sensor.kind).collect();
    assert_eq!(kinds, [SensorKind::Gyroscope, SensorKind::Gravity, SensorKind::Vendor]);

    let gyro_id = reader.sensor_with_kind(SensorKind::Gyroscope).unwrap();
    let recorded_gyro: Vec<_> = reader
        .sensor_lines(gyro_id)
        .unwrap()
        .map(|line| match line.unwrap() {
            SensorLine::Sample(sample) => sample,
            other => panic!("потерь быть не должно: {other:?}"),
        })
        .collect();
    let lead_start = first_frame - 30_000_000;
    let expected: Vec<i64> = gyro_times.iter().copied().filter(|time| *time >= lead_start).collect();
    let got: Vec<i64> = recorded_gyro.iter().map(|sample| sample.time.as_nanos()).collect();
    assert_eq!(
        got, expected,
        "гироскоп — каждое показание от (первый кадр − запас) до последнего, ни одного лишнего"
    );
    assert_eq!(recorded_gyro[0].values.as_slice(), &[(got[0] % 1000) as f32, 1.0, 2.0]);

    let gravity_id = reader.sensor_with_kind(SensorKind::Gravity).unwrap();
    let gravity_lines = reader.sensor_lines(gravity_id).unwrap().count();
    assert!(gravity_lines >= 10, "гравитация записана: {gravity_lines}");

    let light_id = reader.sensor_with_kind(SensorKind::Vendor).unwrap();
    let light_sensor = reader
        .sensors()
        .into_iter()
        .find(|(id, _)| *id == light_id)
        .unwrap()
        .1
        .clone();
    let described = light_sensor.description.expect("описание датчика записано");
    assert_eq!(described.value_count, 16);
    assert_eq!(
        described.version, None,
        "«NDK не отдаёт» — пусто в файле, а не заглушка и не ноль"
    );
    assert_eq!(described.max_range, None);
    assert_eq!(described.reporting_mode, Some(SensorReporting::OnChange));
    assert_eq!(described.is_wake_up, Some(false));
    assert_eq!(
        described.fifo_max_events,
        Some(-1),
        "-1 платформы хранится как отдано: описание не чинится"
    );
    assert_eq!(described.fifo_reserved_events, Some(0), "ноль — настоящее значение");
    assert_eq!(described.platform_string_type, "test.light");
    let light_lines: Vec<_> = reader
        .sensor_lines(light_id)
        .unwrap()
        .map(|line| line.unwrap())
        .collect();
    assert_eq!(light_lines.len(), 1);

    assert_eq!(
        reader.config(&ConfigPart::White).unwrap(),
        Some(white_snapshot().json_text.into_bytes())
    );
}

#[test]
fn a_sensor_ring_overrun_is_a_loss_line_that_starts_after_the_last_recorded_sample() {
    let mut config = test_config();
    config.sensor_poll_ms = 20;
    let rig = SceneRig::with_options(
        "sensor-loss",
        RigOptions {
            config,
            ..RigOptions::default()
        },
    );
    let gyro_ring = Arc::new(MotionRing::new(NonZeroUsize::new(8).unwrap()));
    let setup = SceneSetup {
        sensors: vec![
            SensorFeed::gyroscope(Arc::clone(&gyro_ring), descriptor(SensorKind::Gyroscope, "gyro", 3)).unwrap(),
        ],
        ..SceneSetup::default()
    };
    let run = rig.prepare("scene-sensor-loss", setup).expect("сцена готовится");
    let boundary = rig.start_recording(&run, 1);
    let base = rig.main.timestamp_of(boundary.0).as_nanos();
    rig.main.offer_settled(1 + 2); // первый кадр записан: читатель датчика открыт

    for step in 0..4 {
        gyro_ring.push(gyro_at(base + step * 2_500_000));
    }
    std::thread::sleep(Duration::from_millis(400)); // дочитано: двадцать опросов с запасом
    for step in 4..44 {
        gyro_ring.push(gyro_at(base + step * 2_500_000)); // 40 отсчётов в кольцо на 8: 32 вытеснено
    }
    std::thread::sleep(Duration::from_millis(400));
    let snapshot_counters = run.scene.snapshot().counters;
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(snapshot_counters.sensor_samples_rejected, 0);
    finished.assert_verifies();
    let reader = finished.reader();
    let id = reader.sensor_with_kind(SensorKind::Gyroscope).unwrap();
    let lines: Vec<SensorLine> = reader.sensor_lines(id).unwrap().map(|line| line.unwrap()).collect();
    let losses: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            SensorLine::Lost(loss) => Some(*loss),
            SensorLine::Sample(_) => None,
        })
        .collect();
    assert_eq!(losses.len(), 1, "{lines:?}");
    assert_eq!(losses[0].samples, Some(32));
    assert_eq!(
        losses[0].after,
        Some(BoottimeNanos::from_nanos(base + 3 * 2_500_000)),
        "после последнего записанного"
    );
    assert_eq!(
        losses[0].before,
        BoottimeNanos::from_nanos(base + 36 * 2_500_000),
        "до первого уцелевшего"
    );
    let samples = lines
        .iter()
        .filter(|line| matches!(line, SensorLine::Sample(_)))
        .count();
    assert_eq!(samples, 4 + 8, "записаны 4 до потери и 8 уцелевших после");
}

fn mono_pcm16() -> AudioFormat {
    AudioFormat {
        encoding: AudioSampleEncoding::Pcm16Le,
        sample_rate_hz: 48_000,
        channel_count: 1,
        backend: AudioActualBackend::AAudioUnprocessed,
        source: AudioInputSource::BuiltIn,
    }
}

fn block(index: u8) -> AudioBlockInput {
    AudioBlockInput {
        time: BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS + i64::from(index) * 2_000_000),
        time_source: AudioTimeSource::Platform,
        frames: 100,
        bytes: vec![index; 200],
    }
}

#[test]
fn audio_blocks_land_in_the_scene_byte_for_byte_with_the_capture_failure_named() {
    let rig = SceneRig::new("audio");
    let mut run = rig.prepare_ok("scene-audio");
    let mut sender = run.scene.take_audio_sender().expect("вход звука выдан");
    assert!(run.scene.take_audio_sender().is_none(), "вход звука один");
    rig.start_recording(&run, 1);

    sender.open(mono_pcm16()).expect("формат объявлен");
    for index in 0..3 {
        assert_eq!(sender.push_block(block(index)).unwrap(), AudioPushOutcome::Queued);
    }
    sender
        .capture_failed("микрофон занят".to_owned())
        .expect("сбой захвата назван");
    rig.main.offer_settled(1 + 2);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    finished.assert_verifies();
    let reader = finished.reader();
    let audio = reader.audio().expect("дорожка звука есть");
    let lines: Vec<AudioLine> = audio.lines().map(|line| line.unwrap()).collect();
    assert!(matches!(lines[0], AudioLine::Opened { .. }));
    let blocks: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            AudioLine::Block(block) => Some(*block),
            _ => None,
        })
        .collect();
    assert_eq!(blocks.len(), 3);
    for (index, recorded) in blocks.iter().enumerate() {
        assert_eq!(
            audio.read_block(recorded).unwrap(),
            vec![index as u8; 200],
            "байты блока те же"
        );
        assert_eq!(recorded.time, block(index as u8).time);
    }
    assert!(matches!(
        lines.last(),
        Some(AudioLine::Gap(AudioGap { cause: AudioGapCause::CaptureFailed { message }, .. })) if message == "микрофон занят"
    ));
}

#[test]
fn audio_that_the_recorder_cannot_take_becomes_a_named_gap_with_the_lost_frame_count() {
    // Накопитель держит запись кадра: стадия записи занята, очередь звука (8) заполняется.
    let gate = WriteGate::closed();
    let _open_on_exit = OpenGateOnDrop(Arc::clone(&gate));
    let (storage, probe) = ScriptedStorage::new(SinkBehavior {
        gate: Some(Arc::clone(&gate)),
        ..SinkBehavior::default()
    });
    let rig = SceneRig::with_options(
        "audio-overflow",
        RigOptions {
            storage,
            ..RigOptions::default()
        },
    );
    let mut run = rig.prepare_ok("scene-audio-overflow");
    let mut sender = run.scene.take_audio_sender().expect("вход звука");
    rig.start_recording(&run, 1);
    rig.main.offer_next_frame();
    rig.main.offer_next_frame();
    wait_for("запись кадра началась и стоит", || {
        probe.started.load(std::sync::atomic::Ordering::SeqCst) >= 1
    });

    sender.open(mono_pcm16()).unwrap();
    let mut queued = 0;
    let mut overflowed = 0;
    for index in 0..20 {
        match sender.push_block(block(index)).unwrap() {
            AudioPushOutcome::Queued => queued += 1,
            AudioPushOutcome::Overflowed => overflowed += 1,
        }
    }
    assert_eq!(queued, 7, "очередь на 8: формат и 7 блоков");
    assert_eq!(overflowed, 13);
    gate.open();
    // Очередь команд одна: кадр, посланный ПОСЛЕ звука, записан только когда весь звук разобран.
    rig.main.offer_next_frame();
    wait_for("очередь звука разобрана", || {
        run.scene.snapshot().main.frames_written >= 2
    });
    assert_eq!(sender.push_block(block(30)).unwrap(), AudioPushOutcome::Queued);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    finished.assert_verifies();
    let reader = finished.reader();
    let lines: Vec<AudioLine> = reader.audio().unwrap().lines().map(|line| line.unwrap()).collect();
    let gaps: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            AudioLine::Gap(gap) => Some(gap.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        gaps,
        [AudioGap {
            cause: AudioGapCause::RecorderOverflow,
            lost_frames: Some(13 * 100)
        }],
        "пробел назван один раз, с числом потерянных звуковых кадров"
    );
    let blocks = lines.iter().filter(|line| matches!(line, AudioLine::Block(_))).count();
    assert_eq!(blocks, 7 + 1);
    // Пробел стоит прямо перед блоком, который идёт после потери.
    let gap_position = lines.iter().position(|line| matches!(line, AudioLine::Gap(_))).unwrap();
    assert!(matches!(&lines[gap_position + 1], AudioLine::Block(after_gap) if after_gap.time == block(30).time));
}

#[test]
fn memory_resets_land_in_the_scene_table_and_a_second_row_for_the_same_owner_is_counted_not_fatal() {
    let rig = SceneRig::new("memory");
    let run = rig.prepare_ok("scene-memory");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);
    let frame = SceneFrameRef {
        stream: SceneStream::Main,
        sequence: boundary,
        sensor_timestamp: rig.main.timestamp_of(boundary.0),
    };
    run.scene
        .record_memory_reset(MemoryReset {
            owner: MemoryOwner::new("denoise_history").unwrap(),
            frame,
        })
        .unwrap();
    run.scene
        .record_memory_kept(MemoryKept {
            owner: MemoryOwner::new("exposure_state").unwrap(),
            reason: KeptReason::Input,
        })
        .unwrap();
    run.scene
        .record_memory_reset(MemoryReset {
            owner: MemoryOwner::new("denoise_history").unwrap(),
            frame,
        })
        .unwrap();
    wait_for("строка отвергнута и посчитана", || {
        run.scene.snapshot().counters.memory_rows_rejected == 1
    });
    rig.main.offer_settled(2);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        finished.ending,
        raw_series::scene::SceneEnding::Stopped,
        "повтор владельца сцену не кончает"
    );
    finished.assert_verifies();
    let reader = finished.reader();
    assert_eq!(reader.memory().resets().len(), 1);
    assert_eq!(reader.memory().resets()[0].owner.as_str(), "denoise_history");
    assert_eq!(reader.memory().resets()[0].frame, frame);
    assert_eq!(reader.memory().kept().len(), 1);
    assert_eq!(reader.memory().kept()[0].owner.as_str(), "exposure_state");
}
