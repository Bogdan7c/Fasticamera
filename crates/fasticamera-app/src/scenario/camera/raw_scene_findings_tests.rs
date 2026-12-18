//! Тесты чтения сцены: числа строки результата сверяются с тем, что синтетический писатель на самом деле записал
//! (`SyntheticTruth`), а не с тем, что насчитал бы сам читатель.

use camera_contract::frame_passport::FrameCaptureMeta;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticScenePlan, SyntheticTruth};
use raw_series::scene::{SceneEnding, SceneId, SceneStream};

use super::super::raw_scene_test_support::ScenesRoot;
use super::*;

fn closed(read: SceneRead) -> SceneFindings {
    match read {
        SceneRead::Closed(findings) => *findings,
        SceneRead::NotClosed { reason } => panic!("сцена должна быть закрытой: {reason}"),
    }
}

#[test]
fn a_plain_scene_reports_its_frames_warm_up_and_ending_as_written() {
    let root = ScenesRoot::new("findings-plain");
    let truth = root.write_plain("plain", 12);

    let findings = closed(read_scene(&root.path().join("plain")));

    assert_eq!(findings.ending.kind, EndingKind::Stopped);
    assert!(findings.ending.kind.is_planned());
    assert_eq!(findings.main.frames, 12);
    assert_eq!(findings.main.frames, truth.frames_of(SceneStream::Main).len() as u64);
    assert_eq!(findings.secondary, None, "вторая камера не открывалась");
    assert_eq!(findings.losses, SceneLosses::default(), "в простой сцене потерь нет");
    assert!(
        findings.reader_warnings.is_empty(),
        "у целой сцены предупреждений читателя нет"
    );
    assert_eq!(findings.warm_up.planned_ms, 3_000.0);
    assert!(
        !findings.warm_up.reached,
        "разгон простой сцены не кончался: полезной части нет"
    );
    assert_eq!(findings.main.useful_frames, 0);
    assert_eq!(findings.main.useful_ms, None);
}

#[test]
fn a_scene_with_everything_matches_the_truth_frame_by_frame_and_loss_by_loss() {
    let root = ScenesRoot::new("findings-everything");
    let truth = root.write_everything("everything");

    let findings = closed(read_scene(&root.path().join("everything")));

    let main = truth.frames_of(SceneStream::Main);
    let secondary = truth.frames_of(SceneStream::Secondary);
    assert_eq!(findings.main.frames, main.len() as u64);
    assert_eq!(
        findings.secondary.as_ref().map(|stream| stream.frames),
        Some(secondary.len() as u64)
    );
    // Потери по причинам: одна потеря камеры, два кадра брошены при смене объектива, один кадр без ответа камеры.
    assert_eq!(findings.losses.camera_lost_frames, 1);
    assert_eq!(findings.losses.discarded_on_stream_change, 2);
    assert_eq!(findings.losses.stream_changes, 1);
    assert_eq!(findings.losses.recorder_lost_frames, 0);
    let unpaired = truth
        .frames
        .iter()
        .filter(|frame| !matches!(frame.header.frame.capture, FrameCaptureMeta::Paired(_)))
        .count() as u64;
    assert!(unpaired >= 1, "в сцене есть кадр без ответа камеры");
    assert_eq!(findings.losses.frames_without_full_result, unpaired);
    // Пауза одна, хотя пауза шла в обоих потоках: считается по основному.
    assert_eq!(findings.losses.pauses, 1);
    assert!(findings.main.segments > 1, "сцена резалась на сегменты");
}

#[test]
fn the_warm_up_end_frame_and_the_useful_part_follow_the_recorded_frame() {
    let root = ScenesRoot::new("findings-warm-up");
    let truth = root.write_everything("warm");
    let end = truth.warm_up_end.expect("в сцене разгон кончился");
    let main = truth.frames_of(SceneStream::Main);
    let end_position = main
        .iter()
        .position(|frame| frame.header.frame.sequence == end.sequence)
        .expect("кадр конца разгона записан");

    let findings = closed(read_scene(&root.path().join("warm")));

    let end_frame = findings.warm_up.end_frame.expect("конец разгона назван");
    assert!(findings.warm_up.reached);
    assert_eq!(end_frame.stream, SceneStream::Main);
    assert_eq!(end_frame.sequence, end.sequence.0);
    assert_eq!(end_frame.index, Some(end_position as u64));
    assert_eq!(
        findings.main.useful_frames,
        (main.len() - end_position) as u64,
        "полезная часть — кадр конца разгона и всё после него"
    );
    let useful_ms = findings.main.useful_ms.expect("в полезной части больше одного кадра");
    assert!(useful_ms > 0.0);
}

/// Метки основного потока из правды синтетической сцены, нс.
fn main_timestamps(truth: &SyntheticTruth) -> Vec<i64> {
    truth
        .frames_of(SceneStream::Main)
        .iter()
        .map(|frame| frame.header.frame.sensor_timestamp.as_nanos())
        .collect()
}

fn useful_plan(name: &str, acts: Vec<SyntheticAct>) -> SyntheticScenePlan {
    SyntheticScenePlan {
        acts,
        ..SyntheticScenePlan::plain(SceneId::new(name).expect("имя"), 0)
    }
}

#[test]
fn the_useful_length_without_a_pause_is_the_span_from_the_warm_up_end_to_the_last_frame() {
    let root = ScenesRoot::new("findings-useful-plain");
    let truth = root.write_scene(
        "useful",
        useful_plan(
            "useful",
            vec![
                SyntheticAct::Frames(6),
                SyntheticAct::EndWarmUp,
                SyntheticAct::Frames(10),
            ],
        ),
    );
    let stamps = main_timestamps(&truth);
    let end_stamp = truth.warm_up_end.expect("разгон кончился").sensor_timestamp.as_nanos();
    let expected_ms = (stamps[stamps.len() - 1] - end_stamp) as f64 / 1_000_000.0;

    let findings = closed(read_scene(&root.path().join("useful")));

    let useful_ms = findings.main.useful_ms.expect("есть полезная часть");
    assert!(
        (useful_ms - expected_ms).abs() < 0.01,
        "{useful_ms} против {expected_ms}"
    );
    assert!(expected_ms > 0.0);
}

#[test]
fn the_pause_is_left_out_of_the_useful_length() {
    let root = ScenesRoot::new("findings-useful-pause");
    let truth = root.write_scene(
        "paused",
        useful_plan(
            "paused",
            vec![
                SyntheticAct::Frames(6),
                SyntheticAct::EndWarmUp,
                SyntheticAct::Frames(4),
                SyntheticAct::Pause { steps: 5 },
                SyntheticAct::Frames(4),
            ],
        ),
    );
    let stamps = main_timestamps(&truth);
    let end_stamp = truth.warm_up_end.expect("разгон кончился").sensor_timestamp.as_nanos();
    // Промежуток через паузу — самый длинный между соседними кадрами: его в полезную длину включать нельзя.
    let across_pause = stamps
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .max()
        .expect("кадры есть");
    let span_with_pause = stamps[stamps.len() - 1] - end_stamp;
    let expected_ms = (span_with_pause - across_pause) as f64 / 1_000_000.0;

    let findings = closed(read_scene(&root.path().join("paused")));

    assert_eq!(findings.losses.pauses, 1);
    let useful_ms = findings.main.useful_ms.expect("есть полезная часть");
    assert!(
        (useful_ms - expected_ms).abs() < 0.01,
        "{useful_ms} против {expected_ms}"
    );
    assert!(
        useful_ms < span_with_pause as f64 / 1_000_000.0 - 1.0,
        "пауза не должна входить в сумму"
    );
}

#[test]
fn the_memory_inventory_names_the_reset_owners_and_the_kept_white() {
    let root = ScenesRoot::new("findings-memory");
    let truth = root.write_everything("memory");

    let findings = closed(read_scene(&root.path().join("memory")));

    assert!(findings.memory.recorded);
    let mut owners: Vec<&str> = findings.memory.reset.iter().map(|row| row.owner.as_str()).collect();
    owners.sort_unstable();
    assert_eq!(owners, ["auto_exposure", "denoise_history", "stabilizer_memory"]);
    assert_eq!(findings.memory.reset.len(), truth.memory_resets.len());
    assert!(findings.memory.white_kept);
    assert_eq!(findings.memory.kept, ["white"]);
}

#[test]
fn sensors_report_samples_losses_and_the_rate_from_the_manifest() {
    let root = ScenesRoot::new("findings-sensors");
    let truth = root.write_everything("sensors");

    let findings = closed(read_scene(&root.path().join("sensors")));

    assert_eq!(findings.sensors.len(), truth.sensors.len());
    for written in &truth.sensors {
        let reported = findings
            .sensors
            .iter()
            .find(|sensor| sensor.file == written.file)
            .unwrap_or_else(|| panic!("датчик {} не назван", written.file));
        assert_eq!(reported.samples, written.samples.len() as u64, "{}", written.file);
        assert!(
            reported.rate_hz.is_some_and(|rate| rate > 1.0),
            "{}: {:?}",
            written.file,
            reported
        );
    }
    let gyro = findings
        .sensors
        .iter()
        .find(|sensor| sensor.kind == SensorKind::Gyroscope)
        .expect("гироскоп есть");
    assert!(gyro.loss_events >= 1, "кольцо гироскопа вытеснило показания: {gyro:?}");
    assert!(gyro.largest_gap_ms.is_some());
}

#[test]
fn every_recorder_ending_is_named_and_only_stop_and_size_limit_are_planned() {
    let root = ScenesRoot::new("findings-endings");
    let size = root.write_ending("size", 4, SceneEnding::SizeLimit);
    assert_eq!(size.summary.ending, SceneEnding::SizeLimit);
    root.write_ending("space", 4, SceneEnding::OutOfSpace);
    root.write_ending(
        "write",
        4,
        SceneEnding::WriteFailed {
            message: "диск".to_owned(),
        },
    );
    root.write_ending("bg", 4, SceneEnding::AppBackgrounded);

    let cases = [
        ("size", EndingKind::SizeLimit, true),
        ("space", EndingKind::OutOfSpace, false),
        ("write", EndingKind::WriteFailed, false),
        ("bg", EndingKind::AppBackgrounded, false),
    ];
    for (name, kind, planned) in cases {
        let findings = closed(read_scene(&root.path().join(name)));

        assert_eq!(findings.ending.kind, kind, "{name}");
        assert_eq!(findings.ending.kind.is_planned(), planned, "{name}");
    }
    let write = closed(read_scene(&root.path().join("write")));
    assert_eq!(
        write.ending.detail.as_deref(),
        Some("диск"),
        "подробность ошибки накопителя не теряется"
    );
}

#[test]
fn a_directory_that_is_not_a_scene_is_not_closed_and_says_why() {
    let root = ScenesRoot::new("findings-not-a-scene");
    let stranger = root.path().join("stranger");
    std::fs::create_dir_all(&stranger).expect("каталог");
    std::fs::write(stranger.join("note.txt"), b"hello").expect("файл");

    match read_scene(&stranger) {
        SceneRead::NotClosed { reason } => {
            assert!(reason.contains("не читается"), "{reason}");
        }
        SceneRead::Closed(_) => panic!("чужой каталог не может быть закрытой сценой"),
    }
}

#[test]
fn a_missing_directory_is_not_closed() {
    let root = ScenesRoot::new("findings-missing");

    assert!(matches!(
        read_scene(&root.path().join("absent")),
        SceneRead::NotClosed { .. }
    ));
}

#[test]
fn pool_exhaustions_come_from_the_closing_manifest_and_zero_is_a_result_too() {
    let root = ScenesRoot::new("findings-pool-exhaustions");
    root.write_scene(
        "pressed",
        SyntheticScenePlan {
            reader_pool_exhaustions: 9,
            ..useful_plan("pressed", vec![SyntheticAct::Frames(4)])
        },
    );
    root.write_scene("calm", useful_plan("calm", vec![SyntheticAct::Frames(4)]));

    let pressed = closed(read_scene(&root.path().join("pressed")));
    let calm = closed(read_scene(&root.path().join("calm")));

    assert_eq!(
        pressed.reader_pool_exhaustions, 9,
        "счётчик манифеста дошёл до фактов сцены"
    );
    assert_eq!(calm.reader_pool_exhaustions, 0);
}
