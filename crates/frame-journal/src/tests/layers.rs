//! Механизм слоёв (E12–E14), проверенный пробным слоем: в продукте слоёв пока нет (FR17).

use std::cell::Cell;

use super::support::{base_record, fast_config, read_lines, start_for};
use crate::directory::JournalDirectory;
use crate::layer::{JournalDesired, JournalLayer, LayerSet};
use crate::outcome::{BeginOutcome, EndOutcome};
use crate::record::ProbeRecord;
use crate::recording::RecordingJournalEnd;
use crate::service::JournalService;
use crate::test_support::TempDir;

fn service_in(temp: &TempDir) -> JournalService {
    JournalService::new(fast_config(), JournalDirectory::new(temp.path())).unwrap()
}

fn begin_path(service: &JournalService, name: &str) -> std::path::PathBuf {
    match service.begin_recording(start_for(name)) {
        BeginOutcome::Started { path } => path,
        other => panic!("{other:?}"),
    }
}

fn end(service: &JournalService) {
    assert!(matches!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::Finished(_)
    ));
}

/// Набор из одного пробного слоя: `LayerSet::all()` теперь включает и продуктовые слои.
fn probe_only() -> LayerSet {
    LayerSet::empty().with(JournalLayer::Probe)
}

fn probe_lines(lines: &[serde_json::Value]) -> Vec<u64> {
    lines
        .iter()
        .filter(|line| line["k"] == "probe")
        .map(|line| line["value"].as_u64().unwrap())
        .collect()
}

#[test]
fn disabled_layer_never_calls_make_but_base_is_written() {
    let temp = TempDir::new("layer-off");
    let service = service_in(&temp);
    let sink = service.sink();
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    let path = begin_path(&service, "off.mov");

    let probe_calls = Cell::new(0);
    sink.emit_probe(|| {
        probe_calls.set(probe_calls.get() + 1);
        ProbeRecord { value: 1 }
    });
    sink.emit_base(base_record);
    end(&service);

    assert_eq!(probe_calls.get(), 0, "выключенный слой не вызывает make");
    assert!(!sink.is_layer_active(JournalLayer::Probe));
    assert!(sink.is_base_active());
    let lines = read_lines(&path);
    assert_eq!(
        lines[0]["layers"],
        serde_json::json!([]),
        "заголовок не называет выключенный слой"
    );
    assert!(probe_lines(&lines).is_empty());
    assert_eq!(
        lines.iter().filter(|line| line["k"] == "action").count(),
        1,
        "основа пишется при любом наборе слоёв"
    );
}

#[test]
fn enabled_layer_is_named_in_header_and_its_records_are_written() {
    let temp = TempDir::new("layer-on");
    let service = service_in(&temp);
    let sink = service.sink();
    service.set_desired(JournalDesired::enabled(probe_only()));
    let path = begin_path(&service, "on.mov");

    assert!(sink.is_layer_active(JournalLayer::Probe));
    sink.emit_probe(|| ProbeRecord { value: 7 });
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], serde_json::json!(["probe"]));
    assert_eq!(probe_lines(&lines), vec![7]);
}

/// E14: набор слоёв фиксируется на старте записи; смена тумблера посреди записи действует со следующей.
#[test]
fn set_desired_during_recording_takes_effect_from_the_next_recording() {
    let temp = TempDir::new("layer-deferred");
    let service = service_in(&temp);
    let sink = service.sink();
    service.set_desired(JournalDesired::enabled(probe_only()));
    let first = begin_path(&service, "first.mov");
    sink.emit_probe(|| ProbeRecord { value: 1 });

    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    assert!(
        sink.is_layer_active(JournalLayer::Probe),
        "посреди записи слой остаётся включённым"
    );
    sink.emit_probe(|| ProbeRecord { value: 2 });
    end(&service);

    assert!(
        !sink.is_layer_active(JournalLayer::Probe),
        "после конца записи желание вступило в силу"
    );
    let calls = Cell::new(0);
    sink.emit_probe(|| {
        calls.set(calls.get() + 1);
        ProbeRecord { value: 3 }
    });
    assert_eq!(calls.get(), 0);
    let second = begin_path(&service, "second.mov");
    end(&service);

    let first_lines = read_lines(&first);
    assert_eq!(first_lines[0]["layers"], serde_json::json!(["probe"]));
    assert_eq!(probe_lines(&first_lines), vec![1, 2]);
    assert_eq!(read_lines(&second)[0]["layers"], serde_json::json!([]));
}

#[test]
fn turning_the_whole_journal_off_during_recording_waits_for_its_end() {
    let temp = TempDir::new("off-deferred");
    let service = service_in(&temp);
    let sink = service.sink();
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    let path = begin_path(&service, "x.mov");

    service.set_desired(JournalDesired::disabled());
    assert!(sink.is_base_active(), "запись продолжается до своего конца");
    sink.emit_base(base_record);
    end(&service);

    assert!(!sink.is_base_active());
    assert_eq!(read_lines(&path).iter().filter(|line| line["k"] == "action").count(), 1);
}
