//! Датчики, звук, конфигурация и журнал сцены: что записано, то и читается; окна по времени совпадают с
//! расчётом по полному списку показаний; потери видны строкой и дырой покрытия.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use std::io::Write;

use common::*;
use raw_series::crc32c::crc32c;
use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};
use raw_series::scene::{
    AUDIO_BYTES_FILE_NAME, AudioBlock, AudioBlockHeader, AudioFormat, AudioGap, AudioGapCause, AudioLine,
    AudioTimeSource, ConfigPart, ProfileName, SceneReadError, SceneVerifyWarning, SceneWriter, SensorKind, SensorLine,
    SensorLoss, SensorWindow, verify_scene,
};
use raw_series::{Checksum, GyroCoverage, GyroPolicy, gyro::slice_between};
use scene_support::sensors::{TestSensor, gravity_as_samples, gyro_as_sample, gyro_as_samples};
use scene_support::*;
use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySample;
use shell_contract::motion::GyroSample;

const START: i64 = 1_000_000_000;
const GYRO_STEP: i64 = 2_500_000;

fn at(nanos: i64) -> BoottimeNanos {
    BoottimeNanos::from_nanos(nanos)
}

/// Писатель с одним кадром: сцена годна, остальное дописывает тест.
fn writer_with_one_frame(scene: &std::path::Path) -> SceneWriter {
    let mut writer = open_main(scene);
    write_plain(&mut writer, MAIN, 0..1);
    writer
}

/// Время гироскопа с номером `index`: 400 Гц от `START`.
fn gyro_time(index: i64) -> i64 {
    START + index * GYRO_STEP
}

/// Гироскоп 480 отсчётов с дырами и потерями: до первого отсчёта, 12 после 119-го, две подряд после 279-го.
/// Возвращает все записанные отсчёты.
fn write_gyro_with_holes(writer: &mut SceneWriter) -> Vec<GyroSample> {
    let mut written = Vec::new();
    let mut gyro = TestSensor::open(writer, SensorKind::Gyroscope);
    gyro.lose(writer, at(gyro_time(0)), 3);
    for (range, loss_before) in [(0..120, 0), (132..280, 12), (288..480, 8)] {
        match loss_before {
            // Обещано чуть раньше, чем показания пошли на самом деле: между потерей и отсчётом есть зазор.
            12 => gyro.lose(writer, at(gyro_time(128)), 8),
            8 => {
                gyro.lose(writer, at(gyro_time(288)), 4);
                gyro.lose(writer, at(gyro_time(288)), 4);
            }
            _ => {}
        }
        let samples: Vec<GyroSample> = range.map(|index| gyro_sample(gyro_time(index))).collect();
        // Пачками разной длины: окно не должно зависеть от границ записей.
        for (number, batch) in samples.chunks(7).enumerate() {
            let (head, tail) = batch.split_at(batch.len().min(1 + number % 7));
            gyro.append(writer, &gyro_as_samples(head));
            gyro.append(writer, &gyro_as_samples(tail));
        }
        written.extend(samples);
    }
    written
}

/// Интервалы запроса: случайные, на самих отсчётах, на краях дыр и вне записи.
fn gyro_queries() -> Vec<(i64, i64)> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as i64
    };
    let lengths = [
        0,
        1,
        GYRO_STEP,
        7_000_000,
        10_000_000,
        25_000_000,
        100_000_000,
        500_000_000,
        2_000_000_000,
    ];
    let mut queries: Vec<(i64, i64)> = (0..400)
        .map(|_| {
            let from = START - 200_000_000 + next() % 1_700_000_000;
            (from, from + lengths[(next() % 9) as usize])
        })
        .collect();
    for index in (0..480).step_by(23) {
        queries.push((gyro_time(index), gyro_time(index)));
        queries.push((gyro_time(index) - 1, gyro_time(index) + 1));
    }
    for edge in [119, 120, 131, 132, 279, 280, 287, 288] {
        let time = gyro_time(edge);
        queries.extend([
            (time, time),
            (time - 10_000_000, time + 10_000_000),
            (time - 100_000_000, time),
        ]);
    }
    queries
}

#[test]
fn gyro_between_gives_exactly_what_slice_between_gives_over_the_whole_list() {
    let dir = TestDir::new("scene-gyro-window");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    let all = write_gyro_with_holes(&mut writer);
    finish_stopped(writer, &scene);
    assert_eq!(all.len(), 120 + 148 + 192);

    let reader = open_reader(&scene);
    let strict = GyroPolicy {
        max_gap: std::time::Duration::from_millis(1),
    };
    let loose = GyroPolicy {
        max_gap: std::time::Duration::from_millis(50),
    };
    let mut seen = [false; 3]; // Full, Gap, NoData: проверка не пустая
    for (from, to) in gyro_queries() {
        for policy in [GyroPolicy::default(), strict, loose] {
            let expected = slice_between(&all, at(from), at(to), policy);
            let actual = reader.gyro_between(at(from), at(to), policy).unwrap();
            assert_eq!(actual, expected, "интервал [{from}; {to}], допуск {policy:?}");
            seen[match expected.coverage {
                GyroCoverage::Full => 0,
                GyroCoverage::Gap { .. } => 1,
                GyroCoverage::NoData => 2,
            }] = true;
        }
    }
    assert_eq!(
        seen, [true; 3],
        "в наборе запросов есть полное покрытие, дыра и пустой интервал"
    );
}

#[test]
fn gyro_between_on_a_scene_without_gyro_has_no_data() {
    let dir = TestDir::new("scene-gyro-empty");
    let scene = dir.path().join("scene");
    finish_stopped(writer_with_one_frame(&scene), &scene);
    let reader = open_reader(&scene);
    let slice = reader
        .gyro_between(at(START), at(START + 100), GyroPolicy::default())
        .unwrap();
    assert_eq!(
        slice,
        slice_between(&[], at(START), at(START + 100), GyroPolicy::default())
    );
    assert_eq!(slice.coverage, GyroCoverage::NoData);
    assert_eq!(reader.gyro_lines().count(), 0);
}

/// Запрос между «показания снова пошли» и первым настоящим отсчётом: сосед слева — отсчёт до потери, иначе
/// дыра выглядела бы покрытой.
#[test]
fn window_that_starts_after_a_loss_still_knows_the_last_sample_before_it() {
    let dir = TestDir::new("scene-window-after-loss");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    let mut gyro = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    gyro.append(
        &mut writer,
        &gyro_as_samples(&[gyro_sample(ms(0)), gyro_sample(ms(100))]),
    );
    gyro.lose(&mut writer, at(ms(150)), 20);
    gyro.lose(&mut writer, at(ms(200)), 20);
    // Писатель держит слово, данное потерей: раньше обещанного отсчётов нет, иначе поиск по времени врал бы.
    assert!(
        gyro.try_append(&mut writer, &[gyro_as_sample(&gyro_sample(ms(199)))])
            .is_err()
    );
    assert!(gyro.try_lose(&mut writer, at(ms(199)), Some(1)).is_err());
    gyro.append(
        &mut writer,
        &gyro_as_samples(&[gyro_sample(ms(205)), gyro_sample(ms(207))]),
    );
    finish_stopped(writer, &scene);

    let slice = open_reader(&scene)
        .gyro_between(at(ms(201)), at(ms(205)), GyroPolicy::default())
        .unwrap();
    assert_eq!(
        slice.coverage,
        GyroCoverage::Gap {
            missing_from: at(ms(100)),
            missing_to: at(ms(205))
        }
    );
}

#[test]
fn gyro_loss_is_visible_as_a_line_and_as_a_coverage_gap() {
    let dir = TestDir::new("scene-gyro-loss");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    // Кадры на краях потери: сцена обязана заметить, что гироскоп не покрывает съёмку.
    write_ok(&mut writer, MAIN, header_ms(0, 300));
    write_ok(&mut writer, MAIN, header_ms(1, 700));
    let ms_time = |milliseconds: i64| ms(milliseconds);
    let before_loss: Vec<GyroSample> = (0..=160)
        .map(|index| gyro_sample(ms_time(0) + index * GYRO_STEP))
        .collect();
    let after_loss: Vec<GyroSample> = (240..=400)
        .map(|index| gyro_sample(ms_time(0) + index * GYRO_STEP))
        .collect();
    let mut gyro = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    gyro.append(&mut writer, &gyro_as_samples(&before_loss));
    gyro.lose(&mut writer, at(ms_time(600)), 80);
    gyro.append(&mut writer, &gyro_as_samples(&after_loss));
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let lines: Vec<SensorLine> = reader.gyro_lines().map(Result::unwrap).collect();
    assert_eq!(lines.len(), 161 + 1 + 161);
    let loss = SensorLoss {
        after: Some(at(ms_time(400))),
        before: at(ms_time(600)),
        samples: Some(80),
    };
    assert_eq!(
        lines[161],
        SensorLine::Lost(loss),
        "потеря стоит на своём месте между отсчётами"
    );
    assert!(matches!(lines[160], SensorLine::Sample(sample) if sample.time == at(ms_time(400))));
    assert!(matches!(lines[162], SensorLine::Sample(sample) if sample.time == at(ms_time(600))));

    let slice = reader
        .gyro_between(at(ms_time(300)), at(ms_time(700)), GyroPolicy::default())
        .unwrap();
    assert_eq!(
        slice.coverage,
        GyroCoverage::Gap {
            missing_from: at(ms_time(400)),
            missing_to: at(ms_time(600))
        }
    );
    assert!(
        slice
            .samples
            .iter()
            .all(|sample| sample.time <= at(ms_time(400)) || sample.time >= at(ms_time(600)))
    );

    let report = verify_scene(&scene).unwrap();
    assert!(report.is_usable(), "{:?}", report.problems);
    let gyro_report = report
        .sensors
        .iter()
        .find(|sensor| sensor.file == "gyro.jsonl")
        .expect("гироскоп в отчёте");
    assert_eq!(gyro_report.summary.samples, 322);
    assert_eq!(gyro_report.summary.lost_samples, 80);
    assert_eq!(gyro_report.summary.largest_gap_nanos, Some(200_000_000));
    assert!(report.warnings.contains(&SceneVerifyWarning::SensorSamplesLost {
        file: "gyro.jsonl".to_owned(),
        samples: 80,
        losses: 1,
    }));
    let uncovered = SceneVerifyWarning::GyroNotCovering {
        coverage: slice.coverage,
    };
    assert!(report.warnings.contains(&uncovered), "{:?}", report.warnings);
}

/// Окно по полному списку, посчитанное в лоб, независимо от читателя.
fn naive_window(all: &[GravitySample], from: i64, to: i64) -> SensorWindow<GravitySample> {
    SensorWindow {
        before: all.iter().rev().find(|sample| sample.time.as_nanos() < from).copied(),
        inside: all
            .iter()
            .filter(|s| (from..=to).contains(&s.time.as_nanos()))
            .copied()
            .collect(),
        after: all.iter().find(|sample| sample.time.as_nanos() > to).copied(),
    }
}

#[test]
fn gravity_between_gives_the_neighbours_around_the_interval() {
    let dir = TestDir::new("scene-gravity");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    let time = |index: i64| START + index * 20_000_000;
    let present: Vec<GravitySample> = (0..50)
        .filter(|index| !(21..25).contains(index))
        .map(|i| gravity_sample(time(i)))
        .collect();
    let mut gravity = TestSensor::open(&mut writer, SensorKind::Gravity);
    gravity.append(&mut writer, &gravity_as_samples(&present[..21]));
    gravity.lose(&mut writer, at(time(25)), 4);
    gravity.append(&mut writer, &gravity_as_samples(&present[21..]));
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let window = |from: i64, to: i64| reader.gravity_between(at(from), at(to)).unwrap();
    let sample = |index: i64| Some(gravity_sample(time(index)));
    let inside = |indices: &[i64]| {
        indices
            .iter()
            .map(|index| gravity_sample(time(*index)))
            .collect::<Vec<_>>()
    };

    let middle = window(time(10) + 5_000_000, time(12) + 5_000_000);
    assert_eq!(
        (middle.before, middle.inside, middle.after),
        (sample(10), inside(&[11, 12]), sample(13))
    );
    let exact = window(time(10), time(10));
    assert_eq!(
        (exact.before, exact.inside, exact.after),
        (sample(9), inside(&[10]), sample(11))
    );
    // Через потерю соседи — настоящие показания по обе стороны, а не строка потери.
    let across_loss = window(time(20) + 1, time(25) - 1);
    assert_eq!(
        (across_loss.before, across_loss.inside, across_loss.after),
        (sample(20), vec![], sample(25))
    );
    let before_first = window(time(0) - 100_000_000, time(0) - 1);
    assert_eq!(
        (before_first.before, before_first.inside, before_first.after),
        (None, vec![], sample(0))
    );
    let after_last = window(time(49) + 1, time(49) + 1_000_000_000);
    assert_eq!(
        (after_last.before, after_last.inside, after_last.after),
        (sample(49), vec![], None)
    );
    for (from, to) in [
        (time(0), time(49)),
        (time(3) - 7, time(30) + 7),
        (time(24), time(26)),
        (time(20), time(25)),
    ] {
        assert_eq!(window(from, to), naive_window(&present, from, to), "[{from}; {to}]");
    }
    assert_eq!(
        reader
            .gravity_lines()
            .filter(|line| matches!(line, Ok(SensorLine::Lost(_))))
            .count(),
        1
    );
}

/// Формат звука с другими параметрами: после переоткрытия блоки читаются по нему.
fn mono_24_bit() -> AudioFormat {
    AudioFormat {
        encoding: AudioSampleEncoding::Pcm24PackedLe,
        sample_rate_hz: 16_000,
        channel_count: 1,
        backend: AudioActualBackend::AAudioUnprocessed,
        source: AudioInputSource::BuiltIn,
    }
}

/// Записанное в звук и то, что обязан вернуть читатель: строки индекса и байты блоков в порядке записи.
#[derive(Default)]
struct AudioScript {
    lines: Vec<AudioLine>,
    bytes: Vec<Vec<u8>>,
    offset: u64,
}

impl AudioScript {
    fn open(&mut self, writer: &mut SceneWriter, format: AudioFormat) {
        writer.open_audio(format).unwrap();
        self.lines.push(AudioLine::Opened { format });
    }

    fn gap(&mut self, writer: &mut SceneWriter, gap: AudioGap) {
        writer.record_audio_gap(gap.clone()).unwrap();
        self.lines.push(AudioLine::Gap(gap));
    }

    /// Блок на `frames` кадров формата `format`; содержимое зависит от `salt` и позиции.
    fn block(&mut self, writer: &mut SceneWriter, format: AudioFormat, frames: u32, time: i64, salt: u8) {
        let length = u64::from(frames) * format.bytes_per_frame();
        let bytes: Vec<u8> = (0..length)
            .map(|n| (n as u8).wrapping_mul(13).wrapping_add(salt))
            .collect();
        let header = AudioBlockHeader {
            time: at(time),
            time_source: AudioTimeSource::Platform,
            frames,
        };
        writer.append_audio(header, &bytes).unwrap();
        self.lines.push(AudioLine::Block(AudioBlock {
            time: at(time),
            time_source: AudioTimeSource::Platform,
            frames,
            offset: self.offset,
            length,
            crc32c: Checksum(crc32c(&bytes)),
        }));
        self.offset += length;
        self.bytes.push(bytes);
    }
}

#[test]
fn audio_keeps_blocks_in_order_with_the_same_bytes_a_reopening_and_gaps() {
    let dir = TestDir::new("scene-audio");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    let (stereo, mono) = (audio_format(), mono_24_bit());
    let mut script = AudioScript::default();
    script.open(&mut writer, stereo);
    script.block(&mut writer, stereo, 10, START, 1);
    script.block(&mut writer, stereo, 20, START + 1_000, 2);
    script.block(&mut writer, stereo, 5, START + 3_000, 3);
    script.gap(
        &mut writer,
        AudioGap {
            cause: AudioGapCause::RecorderOverflow,
            lost_frames: Some(480),
        },
    );
    script.block(&mut writer, stereo, 8, START + 20_000_000, 4);
    script.open(&mut writer, mono); // микрофон открыт заново с другим форматом
    script.block(&mut writer, mono, 7, START + 30_000_000, 5);
    let failed = AudioGapCause::CaptureFailed {
        message: "микрофон отключён".to_owned(),
    };
    script.gap(
        &mut writer,
        AudioGap {
            cause: failed,
            lost_frames: None,
        },
    );
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let audio = reader.audio().expect("дорожка есть");
    let lines: Vec<AudioLine> = audio.lines().map(Result::unwrap).collect();
    assert_eq!(lines, script.lines);
    let blocks = lines.iter().filter_map(|line| {
        if let AudioLine::Block(block) = line {
            Some(block)
        } else {
            None
        }
    });
    for (block, bytes) in blocks.zip(&script.bytes) {
        assert_eq!(&audio.read_block(block).unwrap(), bytes);
    }
    assert_eq!(
        std::fs::read(scene.join(AUDIO_BYTES_FILE_NAME)).unwrap(),
        script.bytes.concat()
    );
    let summary = verify_scene(&scene).unwrap().audio;
    assert_eq!((summary.openings, summary.blocks, summary.gaps), (2, 5, 2));
    assert_eq!(summary.frames, 10 + 20 + 5 + 8 + 7);
}

#[test]
fn synthetic_scene_audio_and_sensor_gaps_come_back_named_and_every_block_checks_out() {
    let dir = TestDir::new("scene-synthetic-sensors");
    let scene = dir.path().join("scene");
    write_synthetic_scene(&scene, &SyntheticScenePlan::everything(scene_id("everything"))).unwrap();
    let reader = open_reader(&scene);
    let audio = reader.audio().unwrap();
    let mut blocks = 0;
    let mut gaps = Vec::new();
    for line in audio.lines().map(Result::unwrap) {
        match line {
            AudioLine::Block(block) => {
                assert_eq!(audio.read_block(&block).unwrap().len() as u64, block.length);
                blocks += 1;
            }
            AudioLine::Gap(gap) => gaps.push(gap.cause),
            AudioLine::Opened { .. } => {}
        }
    }
    assert!(blocks > 10, "{blocks}");
    assert!(
        matches!(gaps.as_slice(), [AudioGapCause::CaptureFailed { .. }]),
        "{gaps:?}"
    );
    // По сценарию кольцо гироскопа теряет показания один раз, гравитация не теряется.
    let losses = |lines: Vec<SensorLine>| lines.iter().filter(|line| matches!(line, SensorLine::Lost(_))).count();
    assert_eq!(losses(reader.gyro_lines().map(Result::unwrap).collect()), 1);
    assert!(
        reader
            .gravity_lines()
            .map(Result::unwrap)
            .all(|line| matches!(line, SensorLine::Sample(_)))
    );
}

#[test]
fn config_returns_the_saved_text_byte_for_byte_and_an_absent_part_is_none() {
    let dir = TestDir::new("scene-config");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    let noise = ProfileName::new("noise").unwrap();
    let motion = ProfileName::new("camera-motion").unwrap();
    let saved = [
        (ConfigPart::AppSettings, "{ \"fps\" :  60 }\n"),
        (ConfigPart::LaunchConfig, "{\"debug\":true}"),
        (
            ConfigPart::DeviceProfile { name: noise.clone() },
            "{\"scale\":1.5e-4,\"имя\":\"шум\"}\n\n",
        ),
        (ConfigPart::DeviceProfile { name: motion.clone() }, "[1, 2,\n 3]"),
    ];
    for (part, text) in &saved {
        writer.store_config(part.clone(), text).unwrap();
    }
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    for (part, text) in &saved {
        assert_eq!(reader.config(part).unwrap().as_deref(), Some(text.as_bytes()), "{part}");
    }
    let absent = [
        ConfigPart::Look,
        ConfigPart::DeviceProfile {
            name: ProfileName::new("other").unwrap(),
        },
    ];
    for part in absent {
        assert_eq!(reader.config(&part).unwrap(), None, "{part}");
    }
    let listed: Vec<ConfigPart> = reader.facts().config.iter().map(|stored| stored.part.clone()).collect();
    assert_eq!(listed, saved.iter().map(|(part, _)| part.clone()).collect::<Vec<_>>());
    // Файл части лежит рядом и называется по части.
    assert_eq!(
        std::fs::read(scene.join("config-device-profile-camera-motion.json")).unwrap(),
        b"[1, 2,\n 3]"
    );
}

#[test]
fn journal_path_gives_the_linked_journal_and_refuses_one_changed_after_closing() {
    let dir = TestDir::new("scene-journal-path");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_config(ConfigPart::Look, "{}").unwrap();
    let abandoned = open_reader(&scene);
    assert_eq!(
        abandoned.journal_path().unwrap(),
        None,
        "у сцены без итога связи с журналом нет"
    );
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let path = reader.journal_path().unwrap().expect("журнал привязан");
    assert_eq!(path, scene.join(JOURNAL_NAME));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{\"k\":\"header\"}\n{\"k\":\"footer\"}\n"
    );
    assert!(reader.config(&ConfigPart::Look).unwrap().is_some());

    // Сумма проверяется при каждом обращении: изменённый после закрытия журнал и конфиг не отдаются.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"x")
        .unwrap();
    std::fs::write(scene.join("config-look.json"), "{ }").unwrap();
    assert!(matches!(reader.journal_path(), Err(SceneReadError::Damaged { .. })));
    assert!(matches!(
        reader.config(&ConfigPart::Look),
        Err(SceneReadError::Damaged { .. })
    ));
}
