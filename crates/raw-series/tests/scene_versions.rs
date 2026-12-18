//! Версии формата: серии версии 1 читаются как сцена из одного сегмента, сцена версии 2 не принимается
//! читателем серий, а неизвестная версия и чужой формат отвергаются с понятным текстом.
//!
//! Бинарь `raw-series-check` на сценах (коды выхода 0 / 1 / 2, на них опирается скрипт переноса) проверен
//! в конце файла: он выбирает правила по версии так же, как `check_recording`.
//!
//! Эталоны серий — замороженные байты в `tests/fixtures/`; ожидания строятся из ответов прежнего читателя
//! серий (`SeriesReader`), который эти же байты читает давно и покрыт своими тестами.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::*;
use damage_support::*;
use raw_series::scene::synthetic::SyntheticScenePlan;
use raw_series::scene::{
    GapKind, RecordingReport, SceneCompletion, SceneEnding, SceneItem, SceneMemory, SceneReadError, SceneReader,
    SceneStream, SceneWarmUp, SegmentOpening, SensorLine, check_recording, verify_scene,
};
use raw_series::{
    ClosingFacts, FORMAT_MARKER, FrameIndex, GyroPolicy, SeriesCompletion, SeriesManifest, SeriesReader,
    SeriesTermination, SeriesWriter, SkipReason,
};
use shell_contract::clock::BoottimeNanos;

const FIXTURES: [&str; 3] = ["v1_series", "v1_series_current", "v1_series_legacy"];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Копия эталона в своём каталоге: её манифест можно подменять.
fn fixture_copy(name: &str, label: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let path = dir.path().join("series");
    copy_directory(&fixture(name), &path);
    (dir, path)
}

fn gyro_window() -> (BoottimeNanos, BoottimeNanos) {
    (
        BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS - 20_000_000),
        BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS + 200_000_000),
    )
}

// --- Серия версии 1 как сцена -----------------------------------------------------------------------------

#[test]
fn every_v1_fixture_opens_as_a_one_segment_scene_with_the_same_frames_answers_and_gyro() {
    for name in FIXTURES {
        let mut series = SeriesReader::open(&fixture(name)).expect("серия читается прежним читателем");
        let mut scene = SceneReader::open(&fixture(name)).expect("серия читается как сцена");
        let manifest = series.manifest().clone();

        let facts = scene.facts().clone();
        assert_eq!(facts.format_version, 1, "{name}");
        assert_eq!(facts.scene_id, manifest.series_id.0, "{name}");
        assert_eq!(facts.memory, SceneMemory::NotRecorded, "{name}");
        assert_eq!(facts.warm_up, SceneWarmUp::NotRecorded, "{name}");
        assert!(
            facts.warm_up.has_useful_part(),
            "{name}: серия без разгона целиком годна"
        );
        assert!(facts.cameras.is_empty(), "{name}");
        assert_eq!(facts.journal, None, "{name}: у серии журнала нет");
        assert_eq!(facts.limits, None, "{name}");
        assert!(facts.config.is_empty(), "{name}");
        assert_eq!(facts.camera_lost_frames, manifest.counters.camera_lost_frames, "{name}");
        let SeriesCompletion::Finished(outcome) = series.completion() else {
            panic!("{name}: эталон закрыт")
        };
        assert_eq!(facts.completion, SceneCompletion::SeriesEnded(outcome), "{name}");
        assert!(scene.audio().is_none(), "{name}");
        assert_eq!(scene.gravity_lines().count(), 0, "{name}");
        assert!(scene.warnings().is_empty(), "{name}: {:?}", scene.warnings());

        assert_eq!(scene.streams(), vec![SceneStream::Main], "{name}");
        let written = series.written_frames().to_vec();
        let segments = scene.segments(SceneStream::Main).expect("сегменты");
        assert_eq!(segments.len(), 1, "{name}: серия — один сегмент");
        assert_eq!(
            (segments[0].opening.clone(), segments[0].first_frame, segments[0].frames),
            (SegmentOpening::StreamOpened, FrameIndex(0), written.len() as u64)
        );
        assert_eq!(
            scene.frame_count(SceneStream::Main).expect("кадров"),
            written.len() as u64,
            "{name}"
        );

        for (position, frame) in written.iter().enumerate() {
            let index = FrameIndex(position as u64);
            let from_series = series.read_frame(index).expect("кадр серии");
            let from_scene = scene.frame(SceneStream::Main, index).expect("кадр сцены");
            assert_eq!(
                from_scene.passport, from_series.passport,
                "{name}: паспорт кадра {position}"
            );
            assert_eq!(from_scene.passport.sequence, frame.sequence, "{name}");
            assert_eq!(
                from_scene.bytes.read_regions().expect("области"),
                from_series.regions,
                "{name}: байты {position}"
            );
        }

        let (from, to) = gyro_window();
        let gyro_series = series
            .gyro_between(from, to, GyroPolicy::default())
            .expect("гироскоп серии");
        let gyro_scene = scene
            .gyro_between(from, to, GyroPolicy::default())
            .expect("гироскоп сцены");
        assert!(
            !gyro_series.samples.is_empty(),
            "{name}: в эталоне нет гироскопа, проверять нечего"
        );
        assert_eq!(gyro_scene, gyro_series, "{name}");
        let lines: Vec<_> = scene.gyro_lines().map(|line| line.expect("строка")).collect();
        assert!(lines.iter().all(|line| matches!(line, SensorLine::Sample(_))), "{name}");
        assert_eq!(lines.len(), gyro_series.samples.len(), "{name}");
    }
}

#[test]
fn recorder_skips_of_a_v1_series_appear_as_gaps_with_their_reason_at_their_place() {
    for name in FIXTURES {
        let series = SeriesReader::open(&fixture(name)).expect("серия");
        let scene = SceneReader::open(&fixture(name)).expect("сцена");
        // Ожидаемые дыры считаются по номерам кадров и пропускам прежнего читателя, а не по ленте.
        let mut expected: Vec<(u64, u64, BTreeMap<SkipReason, u64>)> = Vec::new();
        let written = series.written_frames();
        for position in 1..written.len() {
            let missing = written[position].sequence.0 - written[position - 1].sequence.0 - 1;
            if missing == 0 {
                continue;
            }
            let mut reasons = BTreeMap::new();
            for skipped in series.skipped_frames() {
                let in_hole = skipped.sequence.is_some_and(|sequence| {
                    sequence > written[position - 1].sequence && sequence < written[position].sequence
                });
                if in_hole {
                    *reasons.entry(skipped.reason).or_insert(0) += 1;
                }
            }
            expected.push((position as u64, missing, reasons));
        }
        let gaps: Vec<(u64, u64, BTreeMap<SkipReason, u64>)> = stream_timeline_items(&scene, SceneStream::Main)
            .into_iter()
            .filter_map(|item| match item {
                SceneItem::Gap(gap) => match gap.kind {
                    GapKind::RecorderLost { frames, reasons } => Some((gap.before.0, frames, reasons)),
                    other => panic!("{name}: в серии нет дыр такого вида: {other:?}"),
                },
                _ => None,
            })
            .collect();
        assert_eq!(gaps, expected, "{name}");
    }
    // Замороженный эталон: кадры камеры 0, 1, 3; кадр 2 пропущен из-за очереди.
    let scene = SceneReader::open(&fixture("v1_series")).expect("сцена");
    let items = stream_timeline_items(&scene, SceneStream::Main);
    let shape: Vec<String> = items
        .iter()
        .map(|item| match item {
            SceneItem::StreamBegan(_) => "поток".to_owned(),
            SceneItem::Frame(frame) => format!("кадр {}", frame.passport.sequence.0),
            SceneItem::Gap(gap) => format!("дыра перед {}: {:?}", gap.before.0, gap.kind),
        })
        .collect();
    let reasons = BTreeMap::from([(SkipReason::QueueOverflow, 1)]);
    assert_eq!(
        shape,
        vec![
            "поток".to_owned(),
            "кадр 0".to_owned(),
            "кадр 1".to_owned(),
            format!("дыра перед 2: {:?}", GapKind::RecorderLost { frames: 1, reasons }),
            "кадр 3".to_owned(),
        ]
    );
}

// --- Читатели не путают версии ----------------------------------------------------------------------------------

/// Понятный отказ по версии: называет версию и «не поддерживается», а не «нет поля».
fn assert_clear_version_refusal(text: &str, version: u32, what: &str) {
    assert!(
        text.contains(&format!("версии {version}")),
        "{what}: нет номера версии: {text}"
    );
    assert!(text.contains("не поддерживается"), "{what}: нет отказа: {text}");
    for confusing in ["missing field", "нет поля", "unknown variant", "expected"] {
        assert!(!text.contains(confusing), "{what}: путаный текст «{confusing}»: {text}");
    }
}

#[test]
fn series_readers_answer_version_2_is_not_supported_on_a_scene_and_not_a_missing_field() {
    let scene = everything_scene("versions-v2-in-v1-readers");
    let by_series_reader = SeriesReader::open(&scene.path).expect_err("читатель серий принял сцену");
    assert_clear_version_refusal(&by_series_reader.to_string(), 2, "SeriesReader::open");
    let by_manifest = SeriesManifest::read_from(&scene.path).expect_err("манифест серии принял сцену");
    assert_clear_version_refusal(&by_manifest.to_string(), 2, "SeriesManifest::read_from");
    let by_verify = raw_series::verify(&scene.path).expect_err("проверка серий приняла сцену");
    assert_clear_version_refusal(&by_verify.to_string(), 2, "verify");
}

#[test]
fn manifest_of_version_3_sealed_or_bare_is_refused_by_both_readers_with_a_clear_message() {
    let scene = everything_scene("versions-v3-scene");
    let original = read_bytes(&scene.path.join("series.json"));
    let set_version =
        |version: u32| move |text: String| text.replacen("\"version\": 2", &format!("\"version\": {version}"), 1);
    for version in [3u32, 4, 99] {
        let variants = [
            ("запечатанный", reseal_manifest(&original, set_version(version))),
            ("голый", bare_manifest(&original, set_version(version))),
        ];
        for (kind, manifest) in variants {
            std::fs::write(scene.path.join("series.json"), manifest).expect("подменить манифест");
            let what = format!("версия {version}, {kind}");
            let errors = [
                SceneReader::open(&scene.path).expect_err(&what).to_string(),
                check_recording(&scene.path).expect_err(&what).to_string(),
                verify_scene(&scene.path).expect_err(&what).to_string(),
                SeriesReader::open(&scene.path).expect_err(&what).to_string(),
                SeriesManifest::read_from(&scene.path).expect_err(&what).to_string(),
            ];
            for text in errors {
                assert_clear_version_refusal(&text, version, &what);
            }
            assert!(
                matches!(SceneReader::open(&scene.path), Err(SceneReadError::UnsupportedVersion { found }) if found == version),
                "{what}"
            );
        }
    }
    // Серия с версией из будущего отвергается так же.
    let (_dir, series) = fixture_copy("v1_series", "versions-v3-series");
    let manifest = read_bytes(&series.join("series.json"));
    let future = String::from_utf8(manifest)
        .expect("UTF-8")
        .replacen("\"version\": 1", "\"version\": 3", 1);
    std::fs::write(series.join("series.json"), future).expect("подменить манифест");
    assert_clear_version_refusal(
        &SceneReader::open(&series).expect_err("сцена").to_string(),
        3,
        "серия 3, сцена",
    );
    assert_clear_version_refusal(
        &SeriesReader::open(&series).expect_err("серия").to_string(),
        3,
        "серия 3, серия",
    );
}

#[test]
fn foreign_format_marker_is_refused_by_both_readers_and_the_message_names_it() {
    let scene = everything_scene("versions-foreign");
    let original = read_bytes(&scene.path.join("series.json"));
    let foreign = |text: String| {
        text.replacen(
            &format!("\"format\": \"{FORMAT_MARKER}\""),
            "\"format\": \"other-format\"",
            1,
        )
    };
    for (kind, manifest) in [
        ("запечатанный", reseal_manifest(&original, foreign)),
        ("голый", bare_manifest(&original, foreign)),
    ] {
        std::fs::write(scene.path.join("series.json"), manifest).expect("подменить манифест");
        let errors = [
            SceneReader::open(&scene.path).expect_err(kind).to_string(),
            check_recording(&scene.path).expect_err(kind).to_string(),
            SeriesReader::open(&scene.path).expect_err(kind).to_string(),
            SeriesManifest::read_from(&scene.path).expect_err(kind).to_string(),
        ];
        for text in errors {
            assert!(text.contains("other-format"), "{kind}: чужой маркер не назван: {text}");
            assert!(text.contains("не поддерживается"), "{kind}: нет отказа: {text}");
        }
    }
}

// --- check_recording выбирает правила по версии -----------------------------------------------------------------

fn write_series_ended_by_write_failure(directory: &Path) {
    let mut writer = SeriesWriter::create(directory, default_start("v1-failed")).expect("создать серию");
    writer.write_frame(header_for(0), &buffer_for(0)).expect("кадр");
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::WriteFailed {
                message: "диск отказал".to_owned(),
            },
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
        })
        .expect("закрыть серию");
}

#[test]
fn check_recording_judges_a_series_by_series_rules_and_a_scene_by_scene_rules() {
    // Серия, оборванная отказом накопителя, негодна; сцена с тем же концом — целая запись до последнего кадра.
    let dir = TestDir::new("versions-check-recording");
    let series_path = dir.series_dir();
    write_series_ended_by_write_failure(&series_path);
    let series_report = check_recording(&series_path).expect("серия проверяется");
    assert!(matches!(series_report, RecordingReport::Series(_)));
    assert!(
        !series_report.is_usable(),
        "по правилам серии отказ накопителя — проблема"
    );

    let plan = SyntheticScenePlan {
        ending: SceneEnding::WriteFailed {
            message: "диск отказал".to_owned(),
        },
        ..SyntheticScenePlan::everything(scene_id("versions-check"))
    };
    let scene = scene_from_plan("versions-check-scene", &plan);
    let scene_report = check_recording(&scene.path).expect("сцена проверяется");
    assert!(matches!(scene_report, RecordingReport::Scene(_)));
    assert!(
        scene_report.is_usable(),
        "по правилам сцены причина конца годности не отнимает"
    );

    for name in FIXTURES {
        let report = check_recording(&fixture(name)).expect("эталон проверяется");
        assert!(matches!(report, RecordingReport::Series(_)), "{name}");
        assert!(report.is_usable(), "{name}");
    }
}

// --- Бинарь raw-series-check ------------------------------------------------------------------------------

fn run_check(directory: &Path) -> (i32, serde_json::Value) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_raw-series-check"))
        .arg(directory)
        .output()
        .expect("запустить raw-series-check");
    let json = serde_json::from_slice(&output.stdout).expect("stdout — JSON");
    (output.status.code().expect("код выхода"), json)
}

#[test]
fn check_binary_exits_zero_on_a_whole_scene_whatever_ended_it() {
    use camera_contract::capture_result::SensorTimestamp;
    use raw_series::SkipReason;
    let endings = [
        (SceneEnding::Stopped, "stopped"),
        (SceneEnding::SizeLimit, "size_limit"),
        (SceneEnding::OutOfSpace, "out_of_space"),
        (
            SceneEnding::RecorderLost {
                stream: SceneStream::Main,
                sequence: Some(camera_contract::frame_passport::FrameSequence(133)),
                sensor_timestamp: Some(SensorTimestamp::from_nanos(5_566_666_678)),
                reason: SkipReason::QueueOverflow,
            },
            "recorder_lost",
        ),
        (
            SceneEnding::WriteFailed {
                message: "диск отказал".to_owned(),
            },
            "write_failed",
        ),
    ];
    for (ending, kind) in endings {
        let plan = SyntheticScenePlan {
            ending,
            ..SyntheticScenePlan::everything(scene_id("check-ok"))
        };
        let scene = scene_from_plan("check-ok", &plan);
        let (code, json) = run_check(&scene.path);
        assert_eq!(code, 0, "{kind}: {json}");
        assert_eq!(json["problems"], serde_json::json!([]), "{kind}");
        assert_eq!(json["completion"]["state"], "ended", "{kind}");
        assert_eq!(json["completion"]["ending"]["kind"], kind);
        assert_eq!(json["streams"][0]["frames"], 26, "{kind}");
    }
}

#[test]
fn check_binary_exits_one_on_a_damaged_scene_and_on_a_scene_without_outcome() {
    let scene = everything_scene("check-damaged");
    let site = site_of(&scene.path, SceneStream::Main, 7);
    flip_byte(
        &scene.path.join(&site.frames_file),
        site.within * frame_record_bytes() + 2,
        0xFF,
    );
    let (code, json) = run_check(&scene.path);
    assert_eq!(code, 1, "{json}");
    assert_eq!(json["problems"][0]["problem"], "frame_damaged");
    assert_eq!(json["problems"][0]["stream"], "main");
    assert_eq!(json["problems"][0]["frame"], 7);
    assert_eq!(json["streams"][0]["first_damaged_frame"], 7);

    let abandoned = write_abandoned_scene("check-abandoned", AbandonedTail::AfterLastFrame);
    let (code, json) = run_check(&abandoned.path);
    assert_eq!(code, 1, "{json}");
    assert_eq!(json["completion"]["state"], "abandoned_without_outcome");
    assert!(
        json["problems"]
            .as_array()
            .expect("problems")
            .iter()
            .any(|problem| problem["problem"] == "abandoned_without_outcome"),
        "{json}"
    );
    assert_eq!(json["streams"][0]["frames"], 16, "кадры до обрыва читаются: {json}");
}

#[test]
fn check_binary_exits_two_with_a_clear_message_on_a_damaged_manifest_and_an_unknown_version() {
    let scene = everything_scene("check-manifest");
    let manifest = scene.path.join("series.json");
    let counter_digit = position_of(&manifest, "\"written\": 37") + 12;
    flip_byte(&manifest, counter_digit, 0x01);
    let (code, json) = run_check(&scene.path);
    assert_eq!(code, 2, "{json}");
    let message = json["error"].as_str().expect("текст ошибки");
    assert!(
        message.contains("series.json") && !message.contains("не поддерживается"),
        "{message}"
    );

    // Версия 3 с честной печатью: манифест цел, но эта сборка такой формат не знает.
    flip_byte(&manifest, counter_digit, 0x01);
    let sealed_v3 = reseal_manifest(&read_bytes(&manifest), |text| {
        text.replacen("\"version\": 2", "\"version\": 3", 1)
    });
    std::fs::write(&manifest, sealed_v3).expect("записать манифест версии 3");
    let (code, json) = run_check(&scene.path);
    assert_eq!(code, 2, "{json}");
    let message = json["error"].as_str().expect("текст ошибки");
    assert!(
        message.contains("версии 3") && message.contains("не поддерживается"),
        "{message}"
    );
}
