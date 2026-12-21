//! Журнал в composition root: тумблер доходит до службы через управляющий поток, `launch_override` сильнее настройки,
//! очистка не трогает открытый журнал, а смена тумблера во время записи действует со следующей.

use frame_journal::{BeginOutcome, ClearOutcome};
use settings_contract::FlightRecorderSwitch;

use super::control::{ControlOutcome, PostOutcome};
use super::launch::FlightRecorderSection;
use super::service_wiring::{FlightRecorder, FlightRecorderLink, RecorderIdentity};
use super::test_support::{
    IDLE_TIMEOUT, TempDirectory, is_closed, journal_files, read_journal, sample_start, start_recorder, test_identity,
};
use crate::runtime_config::RuntimeConfig;

fn settle(link: &FlightRecorderLink) {
    assert!(link.wait_until_idle(IDLE_TIMEOUT), "управляющий поток не освободился");
}

/// Применяет тумблер и ждёт, пока поток управления его исполнит; возвращает «журнал включён» по приёмнику систем.
fn journal_active_after(link: &FlightRecorderLink, setting: FlightRecorderSwitch) -> bool {
    assert_eq!(
        link.post_debug_settings(settings_contract::DebugSettings::default().with_recorder(setting)),
        PostOutcome::Posted
    );
    settle(link);
    link.sink().is_base_active()
}

#[test]
fn the_setting_switches_the_journal_on_and_off_for_every_system_holding_the_sink() {
    let directory = TempDirectory::new("toggle");
    let recorder = start_recorder(directory.path(), None);
    let link = recorder.link().clone();
    // Приёмник раздан ДО включения (так его получают рендер и поток кадров при сборке) и должен ожить сам.
    let sink_given_at_startup = link.sink().clone();
    assert!(!sink_given_at_startup.is_base_active(), "по умолчанию журнал выключен");

    assert!(journal_active_after(&link, FlightRecorderSwitch::On));
    assert!(
        sink_given_at_startup.is_base_active(),
        "раздатый заранее приёмник включился"
    );
    assert!(!journal_active_after(&link, FlightRecorderSwitch::Off));
    assert!(!sink_given_at_startup.is_base_active());
}

#[test]
fn launch_override_wins_over_the_setting_in_both_directions() {
    for (launch_override, setting, expected_active) in [
        (Some("on"), FlightRecorderSwitch::Off, true),
        (Some("off"), FlightRecorderSwitch::On, false),
        (None, FlightRecorderSwitch::On, true),
        (None, FlightRecorderSwitch::Off, false),
    ] {
        let directory = TempDirectory::new("override");
        let recorder = start_recorder(directory.path(), launch_override);
        assert_eq!(
            journal_active_after(recorder.link(), setting),
            expected_active,
            "override {launch_override:?}, настройка {setting:?}"
        );
    }
}

#[test]
fn a_toggle_during_a_recording_takes_effect_from_the_next_recording_and_does_not_cut_the_open_file() {
    let directory = TempDirectory::new("deferred");
    let recorder = start_recorder(directory.path(), None);
    let link = recorder.link().clone();
    assert!(journal_active_after(&link, FlightRecorderSwitch::On));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("журнал включён: запись должна открыться");
    };

    // Человек выключил тумблер посреди записи.
    assert!(
        journal_active_after(&link, FlightRecorderSwitch::Off),
        "во время записи журнал остаётся включённым: смена действует со следующей записи (E14)"
    );
    assert!(!is_closed(&path), "файл идущей записи не закрылся раньше времени");

    recording.end().expect("журнал открывал этот рекордер");
    assert!(is_closed(&path), "конец записи закрыл файл итогом");
    assert!(
        !link.sink().is_base_active(),
        "отложенное выключение вступило в силу после записи"
    );
    assert_eq!(
        recording.begin(|_| sample_start("VID_2.mp4")),
        BeginOutcome::Off,
        "следующая запись — уже без журнала"
    );
    assert_eq!(
        journal_files(directory.path()),
        ["VID_1.journal.jsonl"],
        "второго файла нет"
    );
}

#[test]
fn the_latest_desire_wins_and_a_pending_clear_is_not_erased_by_a_toggle() {
    let directory = TempDirectory::new("mailbox");
    let recorder = start_recorder(directory.path(), None);
    let link = recorder.link().clone();

    assert_eq!(link.post_clear(), PostOutcome::Posted);
    assert_eq!(
        link.post_debug_settings(
            settings_contract::DebugSettings::default().with_recorder(settings_contract::FlightRecorderSwitch::On)
        ),
        PostOutcome::Posted
    );
    assert_eq!(
        link.post_debug_settings(
            settings_contract::DebugSettings::default().with_recorder(settings_contract::FlightRecorderSwitch::Off)
        ),
        PostOutcome::Posted
    );
    settle(&link);

    assert!(!link.sink().is_base_active(), "последнее желание — выкл");
    let outcomes = link.drain_outcomes();
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, ControlOutcome::Cleared(ClearOutcome::Cleared(_)))),
        "просьба очистки исполнена, хотя после неё пришёл тумблер: {outcomes:?}"
    );
    assert_eq!(
        outcomes.iter().rev().find_map(|outcome| match outcome {
            ControlOutcome::DesiredApplied(desired) => Some(desired.enabled),
            ControlOutcome::Cleared(_) => None,
        }),
        Some(false),
        "службе передано именно последнее желание: {outcomes:?}"
    );
}

#[test]
fn clearing_deletes_closed_journals_and_keeps_the_one_being_written() {
    let directory = TempDirectory::new("clear");
    let recorder = start_recorder(directory.path(), None);
    let link = recorder.link().clone();
    assert!(journal_active_after(&link, FlightRecorderSwitch::On));

    let finished = link.recording_journal();
    assert!(matches!(
        finished.begin(|_| sample_start("VID_1.mp4")),
        BeginOutcome::Started { .. }
    ));
    finished.end().expect("закрыт");
    let running = link.recording_journal();
    let BeginOutcome::Started { path: open_path } = running.begin(|_| sample_start("VID_2.mp4")) else {
        panic!("вторая запись открылась");
    };
    assert_eq!(journal_files(directory.path()).len(), 2);

    assert_eq!(link.post_clear(), PostOutcome::Posted);
    settle(&link);

    assert_eq!(
        journal_files(directory.path()),
        ["VID_2.journal.jsonl"],
        "остался только открытый"
    );
    assert!(
        !is_closed(&open_path),
        "открытый журнал не тронут и продолжает писаться"
    );
    let cleared = link.drain_outcomes().into_iter().find_map(|outcome| match outcome {
        ControlOutcome::Cleared(ClearOutcome::Cleared(summary)) => Some(summary),
        _ => None,
    });
    let summary = cleared.expect("исход очистки записан");
    assert_eq!((summary.removed_files, summary.kept_open_journal), (1, true));
    running.end().expect("закрыт");
    assert!(is_closed(&open_path));
}

#[test]
fn without_a_directory_the_journal_is_unavailable_loudly_but_the_camera_side_keeps_working() {
    let launch = super::launch::FlightRecorderSection::default()
        .validate()
        .expect("пустая секция верна");
    let recorder = FlightRecorder::start(&launch, super::test_support::test_identity());
    let link = recorder.link();

    assert!(!link.is_available());
    assert!(
        link.unavailable_reason()
            .is_some_and(|reason| reason.contains("flight_recorder.directory"))
    );
    assert_eq!(
        link.post_debug_settings(
            settings_contract::DebugSettings::default().with_recorder(settings_contract::FlightRecorderSwitch::On)
        ),
        PostOutcome::Unavailable
    );
    assert_eq!(link.post_clear(), PostOutcome::Unavailable);
    assert!(!link.sink().is_base_active(), "приёмник — пустышка");
    assert_eq!(
        link.recording_journal().begin(|_| sample_start("VID.mp4")),
        BeginOutcome::Off
    );
    assert!(link.wait_until_idle(IDLE_TIMEOUT), "ждать нечего");
}

#[test]
fn the_journal_file_of_a_recording_carries_the_header_the_app_gave() {
    let directory = TempDirectory::new("header");
    let recorder = start_recorder(directory.path(), Some("on"));
    let link = recorder.link().clone();
    // Желание «вкл» доставляется вместе с любым тумблером настроек: `launch_override` сильнее него.
    assert!(journal_active_after(&link, FlightRecorderSwitch::Off));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|identity| {
        let mut start = sample_start("VID_77.mov");
        start.device = identity.device.clone();
        start
    }) else {
        panic!("журнал включён переопределением запуска");
    };
    recording.end().expect("закрыт");

    let lines = read_journal(&path);
    assert_eq!(lines[0]["k"], "header");
    assert_eq!(lines[0]["video"]["file_name"], "VID_77.mov");
    assert_eq!(lines[0]["device"]["model"], "test-phone");
    assert_eq!(lines.last().expect("итог")["k"], "footer");
}

#[test]
fn the_simulator_run_of_the_identity_reaches_the_recording_header() {
    let directory = TempDirectory::new("simulator-run");
    let launch = FlightRecorderSection {
        directory: Some(directory.path().to_string_lossy().into_owned()),
        launch_override: Some("on".to_owned()),
        ..FlightRecorderSection::default()
    }
    .validate()
    .expect("секция верна");
    let run = frame_journal::SimulatorRun {
        source: "replay_scene".to_owned(),
        scene: "scene-a".to_owned(),
        details: vec!["2 ← scene-a".to_owned()],
    };
    let recorder = FlightRecorder::start(
        &launch,
        RecorderIdentity {
            simulator: Some(run),
            ..test_identity()
        },
    );
    let link = recorder.link().clone();
    // Переопределение запуска включает журнал, когда поток управления получит настройку отладки.
    assert!(journal_active_after(&link, FlightRecorderSwitch::Off));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_sim.mp4")) else {
        panic!("журнал включён: запись должна открыться");
    };
    recording.end().expect("журнал открывал этот рекордер");

    assert_eq!(read_journal(&path)[0]["simulator"]["scene"], "scene-a");
}

#[test]
fn the_identity_built_from_the_phone_config_has_no_simulator_run() {
    let config = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"info"}"#).expect("конфиг верен");

    assert_eq!(RecorderIdentity::from_config(&config).simulator, None);
}
