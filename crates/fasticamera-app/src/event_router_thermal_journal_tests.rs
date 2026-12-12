//! Маршрутизатор пишет в журнал `thermal_changed` ровно на смену уровня нагрева: показания приходят на каждом опросе.

use std::sync::Arc;
use std::time::Duration;

use frame_journal::BeginOutcome;
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::power::battery_state::fake::FakeBatteryStateSource;
use shell_contract::power::{BatteryState, ChargingState, DeciCelsius, PowerPlug};

use serde_json::Value;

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

    let lines: Vec<Value> = read_journal(&path)
        .into_iter()
        .filter(|line| line["event"] == "thermal_changed")
        .collect();
    let changes: Vec<(String, String)> = lines
        .iter()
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
    // Критерий плана: смена статуса на стенде даёт `thermal_changed` со временем `t` (BOOTTIME) и новым статусом.
    let times: Vec<i64> = lines
        .iter()
        .map(|line| line["t"].as_i64().expect("у записи есть время t"))
        .collect();
    assert!(
        times.iter().all(|time| *time > 0),
        "время — абсолютный BOOTTIME, не ноль: {times:?}"
    );
    assert!(times[0] < times[1], "вторая смена позже первой: {times:?}");
    assert_eq!(
        harness.policy.readings_observed(),
        6,
        "политика по-прежнему видит каждое показание"
    );
}

fn on_battery() -> BatteryState {
    BatteryState {
        charging: ChargingState::Discharging,
        plug: PowerPlug::Unplugged,
        temperature: Some(DeciCelsius::from_deci_celsius(312)),
        level_percent: Some(64),
    }
}

#[test]
fn every_poll_writes_a_power_sample_even_when_the_level_did_not_change() {
    let directory = TempDirectory::new("router-power");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let battery = Arc::new(FakeBatteryStateSource::always(on_battery()));
    assert!(link.attach_battery_source(Arc::clone(&battery) as _, Duration::from_secs(2)));
    // Подключение источника при включённом журнале прогревает кэш одним чтением (без `power_sample`). Оно идёт на
    // потоке выборки асинхронно, поэтому сначала дожидаемся его, а чтения по опросам считаем от этой точки.
    assert!(link.wait_until_idle(IDLE_TIMEOUT), "прогрев кэша батареи закончен");
    let reads_before_polls = battery.reads();
    assert!(
        reads_before_polls <= 1,
        "прогрев — не больше одного чтения: {reads_before_polls}"
    );
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    let mut harness = harness(ScenarioConfig::default());
    harness.router.set_journal_sink(link.thermal_journal());

    // Три опроса на одном уровне: смен нет, а `power_sample` — по одному на опрос, с запасом из показания.
    for headroom in [0.25_f32, 0.5, 0.75] {
        harness.deliver(ShellEvent::ThermalStatus(ThermalReading {
            status: ThermalStatus::Light,
            headroom: ThermalHeadroom::Measured(headroom),
        }));
    }
    assert!(
        link.wait_until_idle(IDLE_TIMEOUT),
        "поток чтения батареи обработал показания"
    );
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    let samples: Vec<&Value> = lines.iter().filter(|line| line["k"] == "power_sample").collect();
    let headrooms: Vec<f64> = samples
        .iter()
        .map(|line| line["headroom"].as_f64().expect("запас"))
        .collect();
    assert_eq!(headrooms, [0.25, 0.5, 0.75], "по записи на опрос, в порядке опросов");
    assert!(samples.iter().all(|line| line["thermal_status"] == "light"));
    assert!(
        samples
            .iter()
            .all(|line| line["battery_level_pct"] == 64 && line["charging"] == "discharging")
    );
    assert!(
        lines.iter().all(|line| line["event"] != "thermal_changed"),
        "повторы одного уровня событий не дают"
    );
    assert_eq!(
        battery.reads() - reads_before_polls,
        3,
        "батарея читалась на потоке выборки по разу на опрос"
    );
}
