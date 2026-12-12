//! Журнал одной записи: открывается только включённым журналом, закрывается только тем, кто его открыл.

use frame_journal::record::{ActionRecord, EventRecord, StaticLabel};
use frame_journal::{BeginOutcome, EndOutcome};
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::recording_journal::RecordingJournal;
use super::test_support::{IDLE_TIMEOUT, TempDirectory, is_closed, read_journal, sample_start, start_recorder};

#[test]
fn a_journal_that_is_off_opens_nothing_and_never_builds_the_header() {
    let directory = TempDirectory::new("off");
    let recorder = start_recorder(directory.path(), None);
    let recording = recorder.link().recording_journal();

    let outcome = recording.begin(|_| panic!("заголовок не должен собираться, пока журнал выключен"));

    assert_eq!(outcome, BeginOutcome::Off);
    assert!(!recording.is_open());
    assert!(!recording.packets_enabled(), "пакеты не пишутся, журнал выключен");
    assert!(recording.end().is_none(), "закрывать нечего");
    assert!(
        std::fs::read_dir(directory.path()).expect("каталог").next().is_none(),
        "файлов нет"
    );
}

#[test]
fn the_default_journal_of_scenario_recorders_is_inert() {
    let recording = RecordingJournal::default();
    assert_eq!(recording.begin(|_| sample_start("VID.mp4")), BeginOutcome::Off);
    recording.action(ActionRecord::RecordStart { boundary_ns: Some(1) });
    recording.event(EventRecord::AttachTimeout);
    assert!(recording.end().is_none());
}

#[test]
fn a_second_recorder_cannot_close_the_journal_of_a_recording_that_is_not_its_own() {
    let directory = TempDirectory::new("foreign-end");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let first = link.recording_journal();
    let second = link.recording_journal();
    let BeginOutcome::Started { path } = first.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("первая запись открылась");
    };

    assert_eq!(
        second.begin(|_| sample_start("VID_2.mp4")),
        BeginOutcome::AlreadyRecording
    );
    assert!(
        second.end().is_none(),
        "второй рекордер журнал не открывал и не закрывает"
    );
    assert!(
        !is_closed(&path),
        "журнал идущей записи цел после отказа второго старта"
    );

    assert!(matches!(first.end(), Some(EndOutcome::Finished(_))));
    assert!(is_closed(&path));
}

#[test]
fn the_packet_flag_is_fixed_by_the_recording_and_actions_land_in_the_open_file() {
    let directory = TempDirectory::new("flag");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let recording = link.recording_journal();
    assert!(!recording.packets_enabled(), "до старта записи флага нет");

    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    assert!(recording.packets_enabled(), "флаг поднят на старте записи");
    recording.action(ActionRecord::RecordStart { boundary_ns: Some(42) });
    recording.event(EventRecord::ArmFailed {
        reason: StaticLabel::new("render_rejected"),
    });
    // Тумблер выключили посреди записи: флаг не меняется до её конца (E14).
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(recording.packets_enabled());
    recording.end().expect("закрыт");
    assert!(!recording.packets_enabled(), "после конца записи флаг снят");

    let lines = read_journal(&path);
    let start = lines
        .iter()
        .find(|line| line["action"] == "record_start")
        .expect("действие записано");
    assert_eq!(start["boundary_ns"], 42);
    let failure = lines
        .iter()
        .find(|line| line["event"] == "arm_failed")
        .expect("событие записано");
    assert_eq!(failure["reason"], "render_rejected");
    assert_eq!(
        lines.last().expect("итог")["events"]["arm_failed"],
        1,
        "итог посчитал событие"
    );
}
