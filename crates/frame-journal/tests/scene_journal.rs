#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Журнал сцены (sim-04, E85): файл в каталоге сцены под именем сцены, заголовок `mode = scene` без `video`,
//! предыстория и события сцены в файле, очистка журналов каталог сцены не видит; журнал видео не изменился.

mod common;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, scene_start_for, service_in};
use frame_journal::record::{
    BaseRecord, EventRecord, MemoryOwner, SceneEndReason, SceneFrameMark, SceneFrameNotRecordedReason, SceneJournalId,
    SceneJournalStream, SceneMemoryResetCause, SceneStreamChange, SceneStreamChangeCause,
};
use frame_journal::{BeginOutcome, ClearOutcome, IoStage, JournalFailure};

fn begin_scene(
    service: &frame_journal::JournalService,
    scene_directory: &std::path::Path,
    scene_id: &str,
) -> std::path::PathBuf {
    match service.begin_scene_recording(scene_start_for(scene_directory, scene_id)) {
        BeginOutcome::Started { path } => path,
        other => panic!("begin_scene_recording: {other:?}"),
    }
}

#[test]
fn scene_journal_lands_in_the_scene_directory_under_the_scene_name() {
    let temp = TempDir::new("scene-place");
    let journals = temp.path().join("flight-recorder");
    let scene_directory = temp.path().join("scenes").join("scene-1");
    std::fs::create_dir_all(&scene_directory).unwrap();
    let service = service_in(&journals, fast_config());
    enable(&service);

    let path = begin_scene(&service, &scene_directory, "scene-1");
    end(&service);

    assert_eq!(path, scene_directory.join("scene-1.journal.jsonl"));
    assert!(
        !journals.exists(),
        "каталог журналов службы сцена не создаёт и не занимает"
    );
    let lines = read_lines(&path);
    assert_eq!(lines.first().unwrap()["k"], "header");
    assert_eq!(lines.last().unwrap()["k"], "footer");
}

#[test]
fn scene_header_has_the_scene_block_and_no_video_block() {
    let temp = TempDir::new("scene-header");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());
    enable(&service);

    let path = begin_scene(&service, temp.path(), "scene-7");
    end(&service);

    let header = read_lines(&path).remove(0);
    assert_eq!(header["schema"], 2);
    assert_eq!(header["mode"], "scene");
    assert_eq!(header["scene"], serde_json::json!({"scene_id": "scene-7"}));
    assert!(header.get("video").is_none(), "у сцены видеофайла нет: {header}");
    assert_eq!(header["settings"]["raw_scene"], true);
    assert_eq!(header["app"]["build_type"], "release");
}

#[test]
fn video_header_keeps_its_keys_and_their_order() {
    let temp = TempDir::new("video-header");
    let service = service_in(temp.path(), fast_config());
    enable(&service);

    let path = begin(&service, "clip.mov");
    end(&service);

    let header_line = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned();
    // Порядок ключей видео прежний; изменились только номер схемы и (у сцены) появление `scene` вместо `video`.
    assert!(
        header_line.starts_with(
            r#"{"k":"header","schema":2,"app":{"version":"0.1.0","build_type":"release"},"device":{"model":"test-phone"},"mode":"video","video":{"file_name":"clip.mov","#
        ),
        "{header_line}"
    );
    assert!(
        !header_line.contains(r#""scene""#),
        "у видео блока сцены нет: {header_line}"
    );
    let after_video = header_line.split(r#""stabilization":"standard"}"#).nth(1).unwrap();
    assert!(
        after_video.starts_with(r#","layers":["#),
        "после video идут layers: {after_video}"
    );
}

#[test]
fn prehistory_and_scene_events_reach_the_scene_journal_in_order() {
    let temp = TempDir::new("scene-events");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());
    enable(&service);
    let sink = service.sink();
    let scene_id = SceneJournalId::new("scene-2").unwrap();

    sink.emit_base(|| camera_frame(1)); // до старта сцены: попадёт в предысторию
    std::thread::sleep(std::time::Duration::from_millis(30));
    let path = begin_scene(&service, temp.path(), "scene-2");
    sink.emit_base(|| BaseRecord::Event(EventRecord::scene_started(scene_id, 120, 3_000_000_000)));
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::memory_reset(
            SceneJournalStream::Main,
            120,
            5_000,
            MemoryOwner::DenoiseHistory,
            SceneMemoryResetCause::SceneStart,
        ))
    });
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::memory_reset(
            SceneJournalStream::Secondary,
            4,
            5_500,
            MemoryOwner::SecondaryWhiteStabilizer,
            SceneMemoryResetCause::SceneStart,
        ))
    });
    sink.emit_base(|| BaseRecord::Event(EventRecord::scene_warm_up_ended(300, 9_000)));
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::scene_frames_discarded(
            SceneJournalStream::Main,
            380,
            382,
            3,
            SceneFrameNotRecordedReason::StreamChanged,
        ))
    });
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::scene_stream_changed(SceneStreamChange::new(
            SceneJournalStream::Main,
            SceneStreamChangeCause::CameraSwitched,
            "1",
            SceneFrameMark {
                seq: 379,
                sensor_ns: 6_000,
            },
            SceneFrameMark {
                seq: 383,
                sensor_ns: 6_900,
            },
            3,
        )))
    });
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::scene_frame_not_recorded(
            SceneJournalStream::Secondary,
            412,
            7_000,
            SceneFrameNotRecordedReason::QueueOverflow,
        ))
    });
    sink.emit_base(|| BaseRecord::Event(EventRecord::scene_ended(SceneEndReason::RecorderLost, Some(411))));
    let summary = end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["prehistory_records"], 1);
    assert_eq!(
        lines[1]["k"], "camera_frame",
        "предыстория идёт сразу после заголовка и у сцены"
    );
    let events: Vec<&str> = lines.iter().filter_map(|line| line["event"].as_str()).collect();
    assert_eq!(
        events,
        [
            "scene_started",
            "memory_reset",
            "memory_reset",
            "scene_warm_up_ended",
            "scene_frames_discarded",
            "scene_stream_changed",
            "scene_frame_not_recorded",
            "scene_ended"
        ]
    );
    let started = lines.iter().find(|line| line["event"] == "scene_started").unwrap();
    assert_eq!(started["scene_id"], "scene-2");
    assert_eq!(started["first_sequence"], 120);
    assert_eq!(started["warm_up_ns"], 3_000_000_000_u64);
    let ended = lines.iter().find(|line| line["event"] == "scene_ended").unwrap();
    assert_eq!(ended["reason"], "recorder_lost");
    assert_eq!(ended["last_seq"], 411);
    let footer = lines.last().unwrap();
    assert_eq!(footer["events"]["scene_started"], 1);
    assert_eq!(footer["events"]["memory_reset"], 2, "по записи на владельца и поток");
    let resets: Vec<(&str, &str)> = lines
        .iter()
        .filter(|line| line["event"] == "memory_reset")
        .map(|line| (line["stream"].as_str().unwrap(), line["owner"].as_str().unwrap()))
        .collect();
    assert_eq!(
        resets,
        [("main", "denoise_history"), ("secondary", "secondary_white_stabilizer")],
        "поток записан у каждого сброса"
    );
    assert_eq!(footer["events"]["scene_ended"], 1);
    assert_eq!(footer["events"]["scene_frames_discarded"], 1);
    assert_eq!(footer["events"]["scene_stream_changed"], 1);
    let discarded = lines
        .iter()
        .find(|line| line["event"] == "scene_frames_discarded")
        .unwrap();
    assert_eq!(
        (
            &discarded["stream"],
            &discarded["first_seq"],
            &discarded["last_seq"],
            &discarded["count"],
            &discarded["reason"]
        ),
        (
            &"main".into(),
            &380.into(),
            &382.into(),
            &3.into(),
            &"stream_changed".into()
        )
    );
    let unrecorded = lines
        .iter()
        .find(|line| line["event"] == "scene_frame_not_recorded")
        .unwrap();
    assert_eq!(unrecorded["stream"], "secondary");
    assert_eq!(summary.records_lost, 0);
}

#[test]
fn clear_journals_never_touches_a_scene_journal_in_another_directory() {
    let temp = TempDir::new("scene-clear");
    let journals = temp.path().join("flight-recorder");
    let scene_directory = temp.path().join("scene-3");
    std::fs::create_dir_all(&scene_directory).unwrap();
    let service = service_in(&journals, fast_config());
    enable(&service);

    let video_journal = begin(&service, "old.mov");
    end(&service);
    let scene_journal = begin_scene(&service, &scene_directory, "scene-3");
    end(&service); // сцена закрыта: «закрытый» журнал, но не в каталоге службы

    let outcome = service.clear_journals();

    let ClearOutcome::Cleared(summary) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(summary.removed_files, 1, "удалён только журнал видео");
    assert!(!video_journal.exists());
    assert!(scene_journal.exists(), "журнал сцены очистка не трогает (E85)");
}

#[test]
fn a_missing_scene_directory_fails_the_start_and_the_service_can_start_again() {
    let temp = TempDir::new("scene-missing");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());
    enable(&service);
    let missing = temp.path().join("no-such-scene");

    let outcome = service.begin_scene_recording(scene_start_for(&missing, "scene-4"));

    assert_eq!(
        outcome,
        BeginOutcome::Failed(JournalFailure::Io {
            stage: IoStage::CreateFile,
            kind: std::io::ErrorKind::NotFound
        })
    );
    assert!(!missing.exists(), "каталог сцены журнал не создаёт");
    // Сбой старта не занял службу: следующая запись начинается.
    std::fs::create_dir(&missing).unwrap();
    let path = begin_scene(&service, &missing, "scene-4");
    end(&service);
    assert!(path.exists());
}

#[test]
fn a_taken_scene_name_is_refused_without_a_suffixed_twin() {
    let temp = TempDir::new("scene-taken");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());
    enable(&service);
    let first = begin_scene(&service, temp.path(), "scene-5");
    end(&service);

    let outcome = service.begin_scene_recording(scene_start_for(temp.path(), "scene-5"));

    assert_eq!(
        outcome,
        BeginOutcome::Failed(JournalFailure::Io {
            stage: IoStage::CreateFile,
            kind: std::io::ErrorKind::AlreadyExists
        })
    );
    let names: Vec<String> = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, [first.file_name().unwrap().to_string_lossy().into_owned()]);
}

#[test]
fn scene_start_follows_the_same_gates_as_video() {
    let temp = TempDir::new("scene-gates");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());

    // Журнал выключен: сцена журнала не получает, и это не сбой.
    assert_eq!(
        service.begin_scene_recording(scene_start_for(temp.path(), "scene-6")),
        BeginOutcome::Off
    );
    assert!(!temp.path().join("scene-6.journal.jsonl").exists());

    enable(&service);
    begin_scene(&service, temp.path(), "scene-6");
    // Запись уже идёт: вторая (любого вида) отклоняется, файл первой цел.
    assert_eq!(
        service.begin_scene_recording(scene_start_for(temp.path(), "scene-6b")),
        BeginOutcome::AlreadyRecording
    );
    assert_eq!(
        service.begin_recording(common::start_for("clip.mov")),
        BeginOutcome::AlreadyRecording
    );
    end(&service);
}
