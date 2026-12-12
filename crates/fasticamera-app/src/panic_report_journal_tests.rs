//! Паника попадает в журнал «чёрный ящик» событием `panic` с потоком, сообщением и местом.

use frame_journal::BeginOutcome;

use super::*;
use crate::flight_recorder::test_support::{TempDirectory, read_journal, sample_start};
use crate::runtime::NativeRuntime;

fn config_with_journal(directory: &std::path::Path) -> String {
    format!(
        r#"{{"build_type":"debug","log_filter":"info","flight_recorder":{{"directory":{},"launch_override":"on"}}}}"#,
        serde_json::to_string(&directory.to_string_lossy()).expect("путь — строка JSON")
    )
}

#[test]
fn a_panic_report_becomes_a_panic_event_in_the_open_journal() {
    let directory = TempDirectory::new("panic");
    let runtime = NativeRuntime::new();
    runtime.initialize(&config_with_journal(directory.path()));
    let journal = runtime.flight_recorder().expect("журнал создан при initialize").clone();
    journal.post_debug_settings(
        settings_contract::DebugSettings::default().with_recorder(settings_contract::FlightRecorderSwitch::Off),
    );
    assert!(journal.wait_until_idle(crate::flight_recorder::test_support::IDLE_TIMEOUT));
    let recording = journal.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };

    note_panic_in_journal(
        &runtime,
        &PanicReport {
            message: "boom".to_owned(),
            location: Some("src/x.rs:1:2".to_owned()),
            thread: "fasticamera-render".to_owned(),
        },
    );
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    let panic = lines
        .iter()
        .find(|line| line["event"] == "panic")
        .expect("событие паники записано");
    assert_eq!(panic["thread"], "fasticamera-render");
    assert_eq!(panic["message"], "boom (at src/x.rs:1:2)");
}

#[test]
fn a_panic_before_the_journal_exists_is_silently_left_to_logcat() {
    // Хук ставится раньше разбора конфига: журнала ещё нет — паника не должна ронять сам хук.
    let runtime = NativeRuntime::new();
    note_panic_in_journal(
        &runtime,
        &PanicReport {
            message: "early".to_owned(),
            location: None,
            thread: "main".to_owned(),
        },
    );
    assert!(runtime.flight_recorder().is_none());
}
