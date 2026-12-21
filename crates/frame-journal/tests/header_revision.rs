#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Свойства процесса в заголовке журнала: ревизия сборки (`header.app.revision`, схема 3) и прогон симулятора
//! (`header.simulator`). Пишутся, когда известны, иначе ключей нет.

mod common;

use common::{TempDir, begin, enable, end, fast_config, read_lines};
use frame_journal::{JournalDirectory, JournalService, SimulatorRun};

fn header_of(service: &JournalService, file_name: &str) -> serde_json::Value {
    enable(service);
    let path = begin(service, file_name);
    end(service);
    read_lines(&path).remove(0)
}

#[test]
fn the_build_revision_reaches_the_header_next_to_version_and_build_type() {
    let temp = TempDir::new("revision-on");
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path()))
        .unwrap()
        .with_build_revision("0123abcd");

    let header = header_of(&service, "rev.mov");

    assert_eq!(header["schema"], 3);
    assert_eq!(
        header["app"],
        serde_json::json!({"version": "0.1.0", "build_type": "release", "revision": "0123abcd"})
    );
}

#[test]
fn without_a_revision_the_header_app_block_is_unchanged() {
    let temp = TempDir::new("revision-off");
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path())).unwrap();

    let header = header_of(&service, "norev.mov");

    assert_eq!(
        header["app"],
        serde_json::json!({"version": "0.1.0", "build_type": "release"}),
        "поле revision не пишется, когда ревизии нет"
    );
}

/// Первая строка файла как есть, байтами.
fn raw_header_of(service: &JournalService, file_name: &str) -> String {
    enable(service);
    let path = begin(service, file_name);
    end(service);
    let text = std::fs::read_to_string(path).unwrap();
    text.lines().next().unwrap().to_owned()
}

#[test]
fn a_phone_header_has_no_simulator_bytes_at_all() {
    let temp = TempDir::new("simulator-off");
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path())).unwrap();

    let line = raw_header_of(&service, "phone.mov");

    // Порядок и состав начала строки — прежние: после `app` сразу `device`.
    let expected_start = r#"{"k":"header","schema":3,"app":{"version":"0.1.0","build_type":"release"},"device":"#;
    assert!(line.starts_with(expected_start), "{line}");
    assert!(!line.contains("simulator"), "{line}");
}

#[test]
fn a_simulator_run_reaches_the_header_without_changing_the_schema() {
    let temp = TempDir::new("simulator-on");
    let service = JournalService::new(fast_config(), JournalDirectory::new(temp.path()))
        .unwrap()
        .with_simulator_run(SimulatorRun {
            source: "replay_scene".to_owned(),
            scene: "scene-a".to_owned(),
            details: vec!["2 ← scene-a".to_owned(), "3 ← scene-b".to_owned()],
        });

    let header = header_of(&service, "simulator.mov");

    assert_eq!(header["schema"], 3);
    assert_eq!(
        header["simulator"],
        serde_json::json!({"source": "replay_scene", "scene": "scene-a", "details": ["2 ← scene-a", "3 ← scene-b"]})
    );
}
