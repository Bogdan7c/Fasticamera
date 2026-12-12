//! Маршрутизатор пишет в журнал `thermal_changed` ровно на смену уровня нагрева: показания приходят на каждом опросе.

use frame_journal::BeginOutcome;
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::*;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, start_recorder};

fn reading(status: ThermalStatus) -> ShellEvent {
    ShellEvent::ThermalStatus(ThermalReading {
        status,
        headroom: ThermalHeadroom::Unavailable,
    })
}

#[test]
fn repeated_polls_of_the_same_level_write_nothing_and_each_change_writes_one_event() {
    let directory = TempDirectory::new("router-thermal");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    let mut harness = harness(ScenarioConfig::default());
    harness.router.set_journal_sink(link.sink().clone());

    for status in [
        ThermalStatus::None,
        ThermalStatus::None,
        ThermalStatus::Moderate,
        ThermalStatus::Moderate,
        ThermalStatus::Moderate,
        ThermalStatus::Light,
    ] {
        harness.deliver(reading(status));
    }
    recording.end().expect("закрыт");

    let changes: Vec<(String, String)> = read_journal(&path)
        .into_iter()
        .filter(|line| line["event"] == "thermal_changed")
        .map(|line| {
            (
                line["from"].as_str().expect("from").to_owned(),
                line["to"].as_str().expect("to").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        changes,
        [("none", "moderate"), ("moderate", "light")].map(|(from, to)| (from.to_owned(), to.to_owned())),
        "шесть опросов — две смены уровня, повторы событий не дали"
    );
    assert_eq!(
        harness.policy.readings_observed(),
        6,
        "политика по-прежнему видит каждое показание"
    );
}
