//! Датчики сцены одним механизмом: каждый вид проходит круг записи и чтения без потери бита, описание и итог
//! лежат в манифесте, нечисловое показание отвергается с именем датчика, а испорченный файл любого датчика
//! называется при проверке.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use damage_support::*;
use raw_series::scene::synthetic::{SyntheticScenePlan, sensor_descriptor};
use raw_series::scene::{
    SceneReadError, SceneVerifyWarning, SensorKind, SensorLine, SensorLoss, SensorSample, SensorValues,
    TooManySensorValues,
};
use scene_support::sensors::TestSensor;
use scene_support::*;
use shell_contract::clock::BoottimeNanos;

/// Начало шкалы времени датчиков в тестах.
const START: i64 = 2_000_000_000;

fn at(nanos: i64) -> BoottimeNanos {
    BoottimeNanos::from_nanos(nanos)
}

const ALL_KINDS: [SensorKind; 6] = [
    SensorKind::Gyroscope,
    SensorKind::Gravity,
    SensorKind::Accelerometer,
    SensorKind::GyroscopeUncalibrated,
    SensorKind::AccelerometerUncalibrated,
    SensorKind::Vendor,
];

/// Числа, на которых теряется бит у небрежной записи: нули обоих знаков, наименьшие, предельные, «неудобные».
fn awkward_numbers() -> Vec<f32> {
    vec![
        0.0,
        -0.0,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::MAX,
        f32::MIN,
        0.1,
        -1.0e-7,
        16_777_217.0,
        std::f32::consts::PI,
    ]
}

/// Показание с номером `position`: нужное виду число значений, взятых из «неудобного» набора по кругу.
fn sample_for(kind: SensorKind, position: i64) -> SensorSample {
    let count = usize::from(sensor_descriptor(kind, None).value_count);
    let numbers = awkward_numbers();
    let values: Vec<f32> = (0..count)
        .map(|slot| numbers[(position as usize + slot * 3) % numbers.len()])
        .collect();
    SensorSample::new(at(START + position * 5_000_000), &values).expect("значений не больше предела")
}

fn bits(sample: &SensorSample) -> Vec<u32> {
    sample.values.as_slice().iter().map(|value| value.to_bits()).collect()
}

#[test]
fn every_kind_of_sensor_survives_the_write_read_circle_bit_for_bit() {
    let dir = common::TestDir::new("sensor-kinds-circle");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let mut written: Vec<Vec<SensorSample>> = Vec::new();
    for kind in ALL_KINDS {
        let mut sensor = TestSensor::open(&mut writer, kind);
        let samples: Vec<SensorSample> = (0..40).map(|position| sample_for(kind, position)).collect();
        // Пачками разной длины: чтение не должно зависеть от границ записей.
        for batch in samples.chunks(7) {
            sensor.append(&mut writer, batch);
        }
        written.push(samples);
    }
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let sensors = reader.sensors();
    assert_eq!(sensors.len(), ALL_KINDS.len());
    for ((id, sensor), (kind, expected)) in sensors.iter().zip(ALL_KINDS.iter().zip(&written)) {
        assert_eq!(sensor.kind, *kind);
        let read: Vec<SensorSample> = reader
            .sensor_lines(*id)
            .expect("строки датчика")
            .map(|line| match line.expect("строка цела") {
                SensorLine::Sample(sample) => sample,
                SensorLine::Lost(loss) => panic!("потери нет в записи: {loss:?}"),
            })
            .collect();
        assert_eq!(read.len(), expected.len(), "{kind:?}");
        for (position, (read, expected)) in read.iter().zip(expected).enumerate() {
            assert_eq!(read.time, expected.time, "{kind:?}, показание {position}");
            assert_eq!(bits(read), bits(expected), "{kind:?}, показание {position}");
        }
        // Окно по времени отдаёт те же биты тем же путём чтения.
        let first = expected[0].time;
        let last = expected[expected.len() - 1].time;
        let window = reader.sensor_window(*id, first, last).expect("окно");
        assert_eq!(window.inside.len(), expected.len(), "{kind:?}");
        assert!(window.before.is_none() && window.after.is_none(), "{kind:?}");
        let inside_bits: Vec<Vec<u32>> = window.inside.iter().map(bits).collect();
        let expected_bits: Vec<Vec<u32>> = expected.iter().map(bits).collect();
        assert_eq!(inside_bits, expected_bits, "{kind:?}");
    }
    assert!(verify_scene_usable(&scene));
}

fn verify_scene_usable(scene: &std::path::Path) -> bool {
    let report = verify(scene);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    report.is_usable()
}

#[test]
fn manifest_holds_the_description_and_the_summary_of_every_sensor() {
    let scene = everything_scene("sensor-manifest");
    let reader = open_reader(&scene.path);
    let facts = reader.sensors();
    assert_eq!(facts.len(), scene.truth.sensors.len());
    for ((id, sensor), truth) in facts.iter().zip(&scene.truth.sensors) {
        assert_eq!(sensor.file, truth.file);
        assert_eq!(sensor.description.as_ref(), Some(&truth.descriptor), "{}", truth.file);
        let summary = sensor.summary.expect("итог по закрытой сцене");
        let counted = reader
            .sensor_lines(*id)
            .unwrap()
            .filter(|line| matches!(line, Ok(SensorLine::Sample(_))))
            .count();
        assert_eq!(summary.samples, counted as u64, "{}", truth.file);
        assert_eq!(counted, truth.samples.len(), "{}", truth.file);
    }
    // Датчик производителя назван по своему типу, а не по виду.
    assert!(
        facts.iter().any(|(_, sensor)| sensor.kind == SensorKind::Vendor
            && sensor.file == "sensor-com-synthetic-sensor-rear-light.jsonl"),
        "{:?}",
        facts.iter().map(|(_, sensor)| &sensor.file).collect::<Vec<_>>()
    );
    // Каждый файл датчика назван в манифесте и отчёте проверки одним и тем же итогом.
    let report = verify(&scene.path);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(report.sensors.len(), facts.len());
    for (read, (_, sensor)) in report.sensors.iter().zip(&facts) {
        assert_eq!(Some(read.summary), sensor.summary, "{}", read.file);
    }
}

#[test]
fn a_second_vendor_sensor_of_the_same_type_gets_a_numbered_file() {
    let dir = common::TestDir::new("sensor-vendor-twice");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let first = TestSensor::open(&mut writer, SensorKind::Vendor);
    let second = TestSensor::open(&mut writer, SensorKind::Vendor);
    assert_ne!(first.id(), second.id());
    finish_stopped(writer, &scene);
    let files: Vec<String> = open_reader(&scene)
        .sensors()
        .iter()
        .map(|(_, sensor)| sensor.file.clone())
        .collect();
    assert_eq!(
        files,
        [
            "sensor-com-synthetic-sensor-rear-light.jsonl",
            "sensor-com-synthetic-sensor-rear-light-2.jsonl"
        ]
    );
}

#[test]
fn a_number_that_is_not_a_number_is_refused_with_the_sensor_name_and_leaves_no_trace() {
    let dir = common::TestDir::new("sensor-not-finite");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let mut gyro = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    gyro.append(&mut writer, &[sample_for(SensorKind::Gyroscope, 0)]);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let sample = SensorSample::new(at(START + 1_000_000_000), &[0.5, bad, 0.5]).unwrap();
        assert_refused(
            &scene,
            "SensorValueNotFinite { sensor: \"Синтетический гироскоп (gyro.jsonl)\"",
            || gyro.try_append(&mut writer, &[sample]),
        );
    }
    // Плохое показание в конце пачки отвергает всю пачку: хороший отсчёт перед ним тоже не записан.
    let good = sample_for(SensorKind::Gyroscope, 1);
    let bad = SensorSample::new(at(START + 1_000_000_000), &[f32::NAN, 0.0, 0.0]).unwrap();
    assert_refused(&scene, "SensorValueNotFinite", || {
        gyro.try_append(&mut writer, &[good, bad])
    });
    // Писатель не отравлен: следующий хороший вызов проходит.
    gyro.append(&mut writer, &[good]);
    finish_stopped(writer, &scene);
    let reader = open_reader(&scene);
    let id = reader.sensor_with_kind(SensorKind::Gyroscope).expect("гироскоп есть");
    assert_eq!(reader.sensor_lines(id).unwrap().count(), 2);
    assert!(verify_scene_usable(&scene));
}

#[test]
fn wrong_value_count_duplicate_kind_and_foreign_loss_are_refused() {
    let dir = common::TestDir::new("sensor-refusals");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let mut accel = TestSensor::open(&mut writer, SensorKind::Accelerometer);
    let two_values = SensorSample::new(at(START), &[1.0, 2.0]).unwrap();
    assert_refused(&scene, "SensorValueCountMismatch", || {
        accel.try_append(&mut writer, &[two_values])
    });
    assert_refused(&scene, "SensorAlreadyOpened", || {
        writer
            .open_sensor(sensor_descriptor(SensorKind::Accelerometer, None))
            .map(drop)
    });
    accel.append(&mut writer, &[sample_for(SensorKind::Accelerometer, 0)]);
    // Потеря обязана назвать последнее записанное показание: чужое время увело бы читателя не туда.
    let wrong_after = SensorLoss {
        after: Some(at(START + 1)),
        before: at(START + 1_000_000),
        samples: None,
    };
    assert_refused(&scene, "SensorLossAfterMismatch", || {
        writer.record_sensor_loss(accel.id(), wrong_after)
    });
    // Описание, где число значений не сходится с видом, не открывает датчик.
    let mut descriptor = sensor_descriptor(SensorKind::Gravity, None);
    descriptor.value_count = 4;
    assert_refused(&scene, "InvalidSensor", || writer.open_sensor(descriptor).map(drop));
    finish_stopped(writer, &scene);
    assert_eq!(open_reader(&scene).sensors().len(), 1);
}

#[test]
fn too_many_values_do_not_fit_into_one_sample() {
    let many = vec![0.0f32; 17];
    assert_eq!(
        SensorValues::from_slice(&many).unwrap_err(),
        TooManySensorValues { given: 17 }
    );
    assert_eq!(SensorValues::from_slice(&many[..16]).unwrap().as_slice().len(), 16);
}

#[test]
fn a_loss_without_a_sample_count_is_a_line_and_a_warning() {
    let dir = common::TestDir::new("sensor-unknown-loss");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_ok(&mut writer, MAIN, header_ms(0, 10));
    let mut light = TestSensor::open(&mut writer, SensorKind::Vendor);
    light.append(&mut writer, &[sample_for(SensorKind::Vendor, 0)]);
    light
        .try_lose(&mut writer, at(START + 500_000_000), None)
        .expect("потеря записана");
    light.append(&mut writer, &[sample_for(SensorKind::Vendor, 200)]);
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let id = reader.sensor_with_kind(SensorKind::Vendor).unwrap();
    let lines: Vec<SensorLine> = reader.sensor_lines(id).unwrap().map(Result::unwrap).collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[1],
        SensorLine::Lost(SensorLoss {
            after: Some(at(START)),
            before: at(START + 500_000_000),
            samples: None,
        })
    );
    let report = verify(&scene);
    assert!(report.is_usable(), "{:?}", report.problems);
    assert!(report.warnings.contains(&SceneVerifyWarning::SensorSamplesLost {
        file: "sensor-com-synthetic-sensor-rear-light.jsonl".to_owned(),
        samples: 0,
        losses: 1,
    }));
}

#[test]
fn a_flipped_byte_or_a_cut_in_any_sensor_file_is_named_with_its_file() {
    let scene = everything_scene("sensor-damage");
    let files: Vec<String> = scene.truth.sensors.iter().map(|sensor| sensor.file.clone()).collect();
    assert_eq!(files.len(), 6, "{files:?}");
    for file in &files {
        let path = scene.path.join(file);
        let original = read_bytes(&path);
        // Байт в середине файла.
        flip_byte(&path, original.len() as u64 / 2, 0x01);
        let report = verify(&scene.path);
        assert!(!report.is_usable(), "{file}: порча не замечена");
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem_file(problem) == Some(file.as_str())),
            "{file}: {:?}",
            report.problems
        );
        std::fs::write(&path, &original).expect("вернуть файл");
        // Обрезанный хвост.
        cut_tail(&path, 9);
        let report = verify(&scene.path);
        assert!(!report.is_usable(), "{file}: обрезание не замечено");
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem_file(problem) == Some(file.as_str())),
            "{file}: {:?}",
            report.problems
        );
        std::fs::write(&path, &original).expect("вернуть файл");
        assert!(verify(&scene.path).is_usable(), "{file}: после починки сцена годна");
    }
}

#[test]
fn vanished_sensor_file_is_a_named_error_for_its_queries_not_an_empty_answer() {
    let scene = everything_scene("sensor-vanished");
    let reader_before = open_reader(&scene.path);
    let accel = reader_before
        .sensor_with_kind(SensorKind::Accelerometer)
        .expect("акселерометр есть");
    std::fs::remove_file(scene.path.join("accel.jsonl")).expect("убрать файл");
    let reader = open_reader(&scene.path);
    let error = reader
        .sensor_lines(accel)
        .unwrap()
        .next()
        .expect("одна строка-ошибка")
        .unwrap_err();
    assert!(
        matches!(&error, SceneReadError::FileAbsent { name } if name == "accel.jsonl"),
        "{error:?}"
    );
    assert!(!verify(&scene.path).is_usable());
}

#[test]
fn plain_plan_still_writes_only_gyro_and_gravity() {
    let plan = SyntheticScenePlan::plain(scene_id("sensor-plain"), 10);
    let scene = scene_from_plan("sensor-plain", &plan);
    let kinds: Vec<SensorKind> = open_reader(&scene.path)
        .sensors()
        .iter()
        .map(|(_, sensor)| sensor.kind)
        .collect();
    assert_eq!(kinds, [SensorKind::Gyroscope, SensorKind::Gravity]);
}

#[test]
fn abandoned_scene_finds_every_sensor_file_including_vendor_ones_but_has_no_descriptions() {
    let dir = common::TestDir::new("sensor-abandoned");
    let scene = dir.path().join("scene");
    let mut expected = Vec::new();
    {
        let mut writer = open_main(&scene);
        write_plain(&mut writer, MAIN, 0..2);
        for kind in [
            SensorKind::Accelerometer,
            SensorKind::Vendor,
            SensorKind::GyroscopeUncalibrated,
        ] {
            let mut sensor = TestSensor::open(&mut writer, kind);
            let samples: Vec<SensorSample> = (0..5).map(|position| sample_for(kind, position)).collect();
            sensor.append(&mut writer, &samples);
            expected.push((kind, samples));
        }
        // Писатель брошен: манифеста с описаниями нет.
    }
    let reader = open_reader(&scene);
    let mut found: Vec<(SensorKind, Vec<SensorSample>)> = Vec::new();
    for (id, sensor) in reader.sensors() {
        assert!(
            sensor.description.is_none() && sensor.summary.is_none(),
            "{}",
            sensor.file
        );
        let samples = reader
            .sensor_lines(id)
            .unwrap()
            .map(|line| match line.unwrap() {
                SensorLine::Sample(sample) => sample,
                SensorLine::Lost(loss) => panic!("{loss:?}"),
            })
            .collect();
        found.push((sensor.kind, samples));
    }
    // Порядок в оборванной сцене — по виду, а не по открытию: сравниваем как множество.
    expected.sort_by_key(|(kind, _)| *kind);
    found.sort_by_key(|(kind, _)| *kind);
    assert_eq!(found.len(), expected.len());
    for ((found_kind, found), (kind, expected)) in found.iter().zip(&expected) {
        assert_eq!(found_kind, kind);
        let found_bits: Vec<Vec<u32>> = found.iter().map(bits).collect();
        let expected_bits: Vec<Vec<u32>> = expected.iter().map(bits).collect();
        assert_eq!(found_bits, expected_bits, "{kind:?}");
    }
}
