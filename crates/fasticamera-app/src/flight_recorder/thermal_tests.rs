//! `thermal_changed`: одно событие на смену уровня, повтор того же уровня события не даёт.

use frame_journal::record::{EventRecord, ThermalLevel};
use frame_journal::{BeginOutcome, JournalSink};
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::thermal::{ThermalHeadroom, ThermalReading, ThermalStatus};

use super::{note_thermal_reading, thermal_change};
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, read_journal, sample_start, start_recorder};

fn reading(status: ThermalStatus) -> ThermalReading {
    ThermalReading {
        status,
        headroom: ThermalHeadroom::Unavailable,
    }
}

#[test]
fn only_a_real_change_between_two_readings_is_an_event() {
    assert_eq!(
        thermal_change(None, ThermalStatus::Severe),
        None,
        "первое показание: «от чего» неизвестно"
    );
    assert_eq!(thermal_change(Some(ThermalStatus::Light), ThermalStatus::Light), None);
    assert_eq!(
        thermal_change(Some(ThermalStatus::Light), ThermalStatus::Moderate),
        Some(EventRecord::ThermalChanged {
            from: ThermalLevel::Light,
            to: ThermalLevel::Moderate
        })
    );
    assert_eq!(
        thermal_change(Some(ThermalStatus::Critical), ThermalStatus::None),
        Some(EventRecord::ThermalChanged {
            from: ThermalLevel::Critical,
            to: ThermalLevel::None
        })
    );
}

/// Как это делает маршрутизатор: прежнее показание — то, что было у политики ДО нового.
fn feed(sink: &JournalSink, readings: &[ThermalStatus]) {
    let mut latest: Option<ThermalReading> = None;
    for status in readings {
        let current = reading(*status);
        note_thermal_reading(sink, latest, &current);
        latest = Some(current);
    }
}

#[test]
fn a_stream_of_repeated_polls_writes_exactly_one_event_per_change() {
    let directory = TempDirectory::new("thermal");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };

    use ThermalStatus::{Light, Moderate, None as Cool};
    // Опросы приходят каждый раз: девять показаний, из них три смены (Cool→Light, Light→Moderate, Moderate→Cool).
    feed(
        link.sink(),
        &[Cool, Cool, Light, Light, Light, Moderate, Moderate, Cool, Cool],
    );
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
        [("none", "light"), ("light", "moderate"), ("moderate", "none")]
            .map(|(from, to)| (from.to_owned(), to.to_owned())),
        "ровно по событию на смену, в порядке смен"
    );
}
