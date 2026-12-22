#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Журнал прогона на ПК (`sim-10`): точный путь, место для записи видео, происхождение `origin` у входов.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::{TempDir, fast_config, read_lines, service_in, start_for};
use frame_journal::input_reader::{JournalInputs, read_journal_inputs};
use frame_journal::record::{
    ActionRecord, AnchoredAction, BaseRecord, RawJsonPayload, SettingChangeEntry, SettingsChangeRecord,
};
use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalClock, JournalDesired, JournalDirectory, JournalService,
    LayerSet, RecordOrigin, RecordingJournalEnd, RunCloseOutcome, RunJournalPath, RunJournalStart, RunOpenOutcome,
    SettingsSnapshot, record::InputKind,
};
use serde_json::Value;

fn run_start() -> RunJournalStart {
    RunJournalStart {
        app: AppInfo {
            version: "0.1.0".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: DeviceInfo { model: "pc".to_owned() },
        settings: SettingsSnapshot::new(),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

fn run_path(directory: &Path) -> RunJournalPath {
    RunJournalPath::from_file_path(&directory.join("run.journal.jsonl")).unwrap()
}

fn desired() -> JournalDesired {
    JournalDesired::enabled(LayerSet::empty())
}

fn actions(lines: &[Value]) -> Vec<(String, Option<String>)> {
    lines
        .iter()
        .filter(|line| line["k"] == "action")
        .map(|line| {
            (
                line["action"].as_str().unwrap().to_owned(),
                line.get("origin").map(|origin| origin.as_str().unwrap().to_owned()),
            )
        })
        .collect()
}

#[test]
fn only_a_journal_file_path_is_accepted_for_a_run() {
    for bad in ["run.journal.jsonl", "/tmp/run.jsonl", "/tmp/.journal.jsonl", "/"] {
        assert!(RunJournalPath::from_file_path(Path::new(bad)).is_err(), "{bad}");
    }
    let path = RunJournalPath::from_file_path(Path::new("/tmp/a/run.journal.jsonl")).unwrap();
    assert_eq!(path.file_path(), Path::new("/tmp/a/run.journal.jsonl"));
}

#[test]
fn a_run_without_video_writes_exactly_the_named_file_and_restores_the_previous_state() {
    let temp = TempDir::new("run-own");
    let folder = temp.path().join("run");
    std::fs::create_dir_all(&folder).unwrap();
    let service = service_in(&temp.path().join("journals"), fast_config());
    let sink = service.sink();

    let opened = service.open_run_journal(run_start(), &run_path(&folder), desired());
    assert_eq!(
        opened,
        RunOpenOutcome::Opened {
            path: folder.join("run.journal.jsonl")
        }
    );
    // Второй прогон и чужой конец записи ничего не меняют.
    assert_eq!(
        service.open_run_journal(run_start(), &run_path(&folder), desired()),
        RunOpenOutcome::Busy
    );
    assert_eq!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::NotRecording
    );
    sink.emit_base(|| BaseRecord::Action(ActionRecord::MeteringPointReset));
    // Запись видео, начатая поверх открытого прогона, второго файла не создаёт.
    assert_eq!(
        service.begin_recording(start_for("clip.mov")),
        BeginOutcome::AlreadyRecording
    );

    let closed = service.close_run_journal();
    assert!(
        matches!(closed, RunCloseOutcome::Closed(EndOutcome::Finished(_))),
        "{closed:?}"
    );
    let lines = read_lines(&folder.join("run.journal.jsonl"));
    assert_eq!(lines[0]["mode"], "run");
    assert!(lines[0].get("video").is_none());
    assert_eq!(actions(&lines), [("metering_point_reset".to_owned(), None)]);
    assert_eq!(lines.last().unwrap()["k"], "footer");
    assert!(
        !sink.is_base_active(),
        "журнал был выключен до прогона и выключен снова"
    );
    assert_eq!(service.close_run_journal(), RunCloseOutcome::NoRun);
}

#[test]
fn a_reserved_place_is_taken_by_the_video_recording_and_nothing_else_is_created() {
    let temp = TempDir::new("run-video");
    let journals = temp.path().join("journals");
    let service = service_in(&journals, fast_config());

    let reserved = service.reserve_run_journal(&run_path(temp.path()), desired());
    let expected = temp.path().join("run.journal.jsonl");
    assert_eq!(reserved, RunOpenOutcome::Reserved { path: expected.clone() });
    assert!(!expected.exists(), "файл открывает сама запись");

    let began = service.begin_recording(start_for("clip.mov"));
    assert_eq!(began, BeginOutcome::Started { path: expected.clone() });
    assert_eq!(service.close_run_journal(), RunCloseOutcome::VideoStillRecording);
    assert!(matches!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::Finished(_)
    ));
    let closed = service.close_run_journal();
    assert!(
        matches!(&closed, RunCloseOutcome::Closed(EndOutcome::Finished(summary)) if summary.path == expected),
        "{closed:?}"
    );
    assert_eq!(read_lines(&expected)[0]["mode"], "video");
    assert!(!journals.exists(), "в каталоге журналов по дате ничего не появилось");
}

#[test]
fn a_reserved_place_without_a_recording_is_reported_as_never_written() {
    let temp = TempDir::new("run-never");
    let service = service_in(&temp.path().join("journals"), fast_config());
    service.reserve_run_journal(&run_path(temp.path()), desired());

    assert_eq!(service.close_run_journal(), RunCloseOutcome::NeverWritten);
    assert!(!temp.path().join("run.journal.jsonl").exists());
}

#[derive(Default)]
struct HandClock(AtomicU64);

impl JournalClock for HandClock {
    fn boottime_ns(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn only_marked_inputs_carry_origin_and_stale_or_repeated_records_do_not() {
    let temp = TempDir::new("run-origin");
    let clock = Arc::new(HandClock::default());
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path().join("journals")))
        .unwrap()
        .with_clock(clock.clone());
    let sink = service.sink();
    service.open_run_journal(run_start(), &run_path(temp.path()), desired());
    let window = Duration::from_millis(100);

    // Повтор состояния в начале файла отметку не забирает, новая запись — забирает, следующая уже без неё.
    sink.attribute_next_input(InputKind::MeteringPointReset, RecordOrigin::Recorded, window);
    sink.emit_base(|| {
        BaseRecord::AnchoredAction(AnchoredAction::repeated_at_file_start(
            ActionRecord::MeteringPointReset,
            None,
        ))
    });
    sink.emit_base(|| BaseRecord::Action(ActionRecord::MeteringPointReset));
    sink.emit_base(|| BaseRecord::Action(ActionRecord::MeteringPointReset));
    // Просроченная отметка (команду отвергли, записи не было) чужой записи не достаётся.
    sink.attribute_next_input(InputKind::PhotoInRecording, RecordOrigin::Agent, window);
    clock.0.store(200_000_000, Ordering::SeqCst);
    sink.emit_base(|| BaseRecord::Action(ActionRecord::PhotoInRecording));
    // Разница настроек забирает обе отметки; агентская побеждает.
    sink.attribute_next_input(InputKind::SettingsChange, RecordOrigin::Recorded, window);
    sink.attribute_next_input(InputKind::SettingsChange, RecordOrigin::Agent, window);
    let change = || {
        BaseRecord::SettingsChange(Box::new(SettingsChangeRecord {
            changes: vec![SettingChangeEntry {
                path: "photo.grid".to_owned(),
                value: RawJsonPayload::from_serializable(&true).unwrap(),
            }],
        }))
    };
    sink.emit_base(change);
    sink.emit_base(change);
    service.close_run_journal();

    let lines = read_lines(&temp.path().join("run.journal.jsonl"));
    let reset = |origin: Option<&str>| ("metering_point_reset".to_owned(), origin.map(str::to_owned));
    assert_eq!(
        actions(&lines),
        [
            reset(None),
            reset(Some("recorded")),
            reset(None),
            ("photo_in_recording".to_owned(), None),
        ]
    );
    let settings: Vec<Option<&str>> = lines
        .iter()
        .filter(|line| line["k"] == "settings_change")
        .map(|line| line.get("origin").and_then(Value::as_str))
        .collect();
    assert_eq!(settings, [Some("agent"), None]);
    // Журнал прогона с полем `origin` читается читателем входов: по нему прогон можно повторить.
    let JournalInputs::Available {
        lines: inputs,
        unreadable_lines,
        ..
    } = read_journal_inputs(&temp.path().join("run.journal.jsonl")).unwrap()
    else {
        panic!("журнал прогона несёт входы");
    };
    assert_eq!(unreadable_lines, 0);
    let kinds: Vec<InputKind> = inputs.iter().map(|line| line.input.kind()).collect();
    assert_eq!(
        kinds,
        [
            InputKind::MeteringPointReset,
            InputKind::MeteringPointReset,
            InputKind::MeteringPointReset,
            InputKind::PhotoInRecording,
            InputKind::SettingsChange,
            InputKind::SettingsChange,
        ]
    );
}

#[test]
fn agent_settings_declared_earlier_are_named_at_the_start_of_every_new_journal() {
    let temp = TempDir::new("run-agent-settings");
    let service = service_in(&temp.path().join("journals"), fast_config());
    service.sink().declare_agent_settings(vec![SettingChangeEntry {
        path: "advanced.metering_period".to_owned(),
        value: RawJsonPayload::from_serializable(&9).unwrap(),
    }]);
    let named = |path: &Path| -> Vec<(String, Value)> {
        read_lines(path)
            .iter()
            .filter(|line| line["k"] == "settings_change")
            .map(|line| (line["origin"].as_str().unwrap().to_owned(), line["changes"].clone()))
            .collect()
    };
    let expected = [(
        "agent".to_owned(),
        serde_json::json!([{"path": "advanced.metering_period", "value": 9}]),
    )];

    service.open_run_journal(run_start(), &run_path(temp.path()), desired());
    service.close_run_journal();
    assert_eq!(named(&temp.path().join("run.journal.jsonl")), expected);

    // Журнал записи видео (место обещано прогоном) называет ту же правку.
    let second = temp.path().join("second.journal.jsonl");
    service.reserve_run_journal(&RunJournalPath::from_file_path(&second).unwrap(), desired());
    service.begin_recording(start_for("clip.mov"));
    service.end_recording(RecordingJournalEnd::now());
    service.close_run_journal();
    assert_eq!(named(&second), expected);
}
