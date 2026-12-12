#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Полный цикл: begin → записи всех видов → end, и сверка файла с тем, что реально отдано.

mod common;

use std::collections::BTreeMap;

use common::{TempDir, begin, enable, end, fast_config, one_of_each_kind, read_lines, service_in, start_for};
use frame_journal::record::{ActionRecord, BaseRecord, CameraFacing, EventRecord, ThermalLevel};
use frame_journal::{BeginOutcome, EndOutcome, IoStage, JournalDesired, JournalFailure, RecordingJournalEnd};
use serde_json::Value;

#[test]
fn full_cycle_file_matches_what_was_emitted() {
    let temp = TempDir::new("cycle");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "VID_0001.mov");
    assert_eq!(path.file_name().unwrap(), "VID_0001.journal.jsonl");

    let mut emitted = 0u64;
    for seq in 0..10 {
        for record in one_of_each_kind(seq) {
            sink.emit_base(|| record);
            emitted += 1;
        }
    }
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::ThermalChanged {
            from: ThermalLevel::None,
            to: ThermalLevel::Light,
        })
    });
    sink.emit_base(|| {
        BaseRecord::Action(ActionRecord::FirstLiveFrame {
            facing: CameraFacing::Back,
        })
    });
    emitted += 2;
    let summary = end(&service);

    let lines = read_lines(&path);
    let header = &lines[0];
    assert_eq!(header["k"], "header");
    assert_eq!(header["schema"], 1);
    assert_eq!(header["layers"], serde_json::json!([]));
    assert_eq!(header["prehistory_records"], 0);
    assert_eq!(header["mode"], "video");
    assert_eq!(header["video"]["file_name"], "VID_0001.mov");
    assert_eq!(header["video"]["width"], 1920);
    assert_eq!(header["app"]["build_type"], "release");
    assert_eq!(header["device"]["model"], "test-phone");
    assert_eq!(header["config"]["queue_capacity"], 8192);
    assert_eq!(header["settings"]["resolution"], "1080p");
    assert!(header["started_ns"].as_u64().unwrap() > 0);
    assert!(header["started_unix_ms"].as_u64().unwrap() > 1_700_000_000_000);

    let footer = lines.last().unwrap();
    assert_eq!(footer["k"], "footer");
    assert_eq!(footer["records_lost"], 0);
    assert!(footer["ended_ns"].as_u64().unwrap() >= header["started_ns"].as_u64().unwrap());

    // counts/events совпадают с реально записанными строками.
    let body = &lines[1..lines.len() - 1];
    assert_eq!(body.len() as u64, emitted);
    let mut actual_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut actual_events: BTreeMap<String, u64> = BTreeMap::new();
    let mut previous_t = 0;
    for line in body {
        let kind = line["k"].as_str().expect("у каждой записи есть k");
        *actual_counts.entry(kind.to_owned()).or_default() += 1;
        if kind == "event" {
            *actual_events
                .entry(line["event"].as_str().unwrap().to_owned())
                .or_default() += 1;
        }
        let t = line["t"].as_u64().expect("у каждой записи есть t");
        assert!(t >= previous_t, "метки одного продюсера не убывают");
        previous_t = t;
    }
    let to_map = |value: &Value| -> BTreeMap<String, u64> {
        value
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, count)| (name.clone(), count.as_u64().unwrap()))
            .collect()
    };
    assert_eq!(to_map(&footer["counts"]), actual_counts);
    assert_eq!(to_map(&footer["events"]), actual_events);
    assert_eq!(actual_counts["camera_frame"], 10);
    assert_eq!(actual_events["frame_lost"], 10);
    assert_eq!(actual_events["thermal_changed"], 1);
    assert_eq!(actual_counts["action"], 1);

    // Отсутствующие поля не пишутся: ни одного null.
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("null"), "в файле не должно быть null");

    assert_eq!(summary.path, path);
    assert_eq!(summary.records_written, emitted);
    assert_eq!(summary.records_lost, 0);
    assert!(!summary.write_failed);
}

#[test]
fn begin_and_end_report_each_state_distinctly() {
    let temp = TempDir::new("states");
    let service = service_in(temp.path(), fast_config());
    assert_eq!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::NotRecording
    );
    assert_eq!(service.begin_recording(start_for("a.mov")), BeginOutcome::Off);

    enable(&service);
    let first = begin(&service, "a.mov");
    assert_eq!(
        service.begin_recording(start_for("a.mov")),
        BeginOutcome::AlreadyRecording
    );
    end(&service);
    assert_eq!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::NotRecording
    );

    // Имя занято — суффикс, а не перезапись.
    let second = begin(&service, "a.mov");
    end(&service);
    assert_ne!(first, second);
    assert_eq!(second.file_name().unwrap(), "a-2.journal.jsonl");
    assert_eq!(read_lines(&first)[0]["k"], "header");
    assert_eq!(read_lines(&second)[0]["k"], "header");
}

#[test]
fn io_failure_on_open_is_an_outcome_not_a_panic_and_recording_state_stays_clean() {
    let temp = TempDir::new("badpath");
    let blocker = temp.path().join("not-a-directory");
    std::fs::write(&blocker, b"x").unwrap();
    let service = service_in(&blocker.join("flight-recorder"), fast_config());
    enable(&service);

    let outcome = service.begin_recording(start_for("a.mov"));

    assert!(
        matches!(
            outcome,
            BeginOutcome::Failed(JournalFailure::Io {
                stage: IoStage::CreateDirectory,
                ..
            })
        ),
        "{outcome:?}"
    );
    assert_eq!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::NotRecording,
        "журнала записи нет"
    );
    // Камера и журнал живы: можно исправить место и начать заново.
    let sink = service.sink();
    sink.emit_base(|| BaseRecord::Action(ActionRecord::PhotoInRecording));
    assert!(sink.is_base_active());
    service.set_desired(JournalDesired::disabled());
}

/// Уровень нагрева на старте попадает в заголовок строкой шкалы; без показаний поле не пишется вовсе.
#[test]
fn header_carries_thermal_level_at_start_only_when_it_is_known() {
    let temp = TempDir::new("thermal-header");
    let service = service_in(temp.path(), fast_config());
    enable(&service);

    let mut warm = start_for("VID_WARM.mov");
    warm.thermal_at_start = Some(ThermalLevel::Moderate);
    let BeginOutcome::Started { path: warm_path } = service.begin_recording(warm) else {
        panic!("запись с известным нагревом должна начаться");
    };
    end(&service);
    let warm_header = read_lines(&warm_path)[0].clone();
    assert_eq!(warm_header["thermal_at_start"], "moderate");

    // Показаний ещё не было: ключа нет совсем (не `null`).
    let unknown_path = begin(&service, "VID_UNKNOWN.mov");
    end(&service);
    let unknown_header = read_lines(&unknown_path)[0].clone();
    assert_eq!(unknown_header["k"], "header");
    assert!(
        unknown_header.get("thermal_at_start").is_none(),
        "при неизвестном нагреве ключа быть не должно: {unknown_header}"
    );
}
