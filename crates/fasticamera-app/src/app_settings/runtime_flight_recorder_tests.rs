//! Тумблер Flight Recorder в исполнителе настроек: желаемое состояние доходит до журнала через управляющий поток,
//! а запрос очистки не ждёт диск на потоке экрана.

use std::sync::Arc;

use camera_screen::CameraActivityWish;
use settings_contract::{FlightRecorderSwitch, SettingChange};

use super::runtime_video_tests::{AcceptingRender, RecordingEngine, SharedEngine, TempDirectory, open_store};
use super::{SettingsRuntime, SettingsWiring};
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, start_recorder};
use crate::flight_recorder::{FlightRecorderLink, PostOutcome};
use crate::still_plan_settings::StillPlanSettingsSource;

fn runtime_over(store: &app_config::SettingsStore, link: &FlightRecorderLink) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: link.clone(),
    };
    wiring.runtime_for_screen(
        Box::new(SharedEngine(Arc::new(RecordingEngine::default()))),
        Arc::new(AcceptingRender),
    )
}

#[test]
fn the_toggle_reaches_the_journal_service_and_follows_every_change_made_on_the_screen() {
    let settings_dir = TempDirectory::new("fr-settings");
    let journal_dir = TempDirectory::new("fr-journal");
    let store = open_store(settings_dir.path());
    let recorder = start_recorder(journal_dir.path(), None);
    let link = recorder.link().clone();
    let mut runtime = runtime_over(&store, &link);

    runtime.drive(CameraActivityWish::Live);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(!link.sink().is_base_active(), "умолчание — журнал выключен");

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    runtime.drive(CameraActivityWish::Live);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(link.sink().is_base_active(), "тумблер включён — журнал включился");

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::Off));
    runtime.drive(CameraActivityWish::Live);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(!link.sink().is_base_active(), "тумблер выключен — журнал выключился");
}

#[test]
fn a_new_screen_resends_the_current_toggle_so_a_restart_keeps_the_journal_on() {
    let settings_dir = TempDirectory::new("fr-restart-settings");
    let journal_dir = TempDirectory::new("fr-restart-journal");
    let store = open_store(settings_dir.path());
    store.apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    let recorder = start_recorder(journal_dir.path(), None);
    let link = recorder.link().clone();

    // Свежий исполнитель (новый экран) знает «неизвестно» и на первом кадре сообщает журналу значение из файла.
    runtime_over(&store, &link).drive(CameraActivityWish::Live);

    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(link.sink().is_base_active());
}

#[test]
fn launch_override_off_keeps_the_journal_off_even_with_the_toggle_on() {
    let settings_dir = TempDirectory::new("fr-override-settings");
    let journal_dir = TempDirectory::new("fr-override-journal");
    let store = open_store(settings_dir.path());
    store.apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    let recorder = start_recorder(journal_dir.path(), Some("off"));
    let link = recorder.link().clone();

    runtime_over(&store, &link).drive(CameraActivityWish::Live);

    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(
        !link.sink().is_base_active(),
        "переопределение запуска сильнее настройки"
    );
    assert!(
        store.snapshot().settings.debug.flight_recorder.is_on(),
        "а сама настройка в файле не тронута: переопределение живёт один запуск"
    );
}

#[test]
fn an_unavailable_journal_leaves_the_toggle_in_place_and_the_screen_working() {
    let settings_dir = TempDirectory::new("fr-unavailable-settings");
    let store = open_store(settings_dir.path());
    let link = FlightRecorderLink::unavailable("нет каталога");
    let mut runtime = runtime_over(&store, &link);

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    let actions = runtime.drive(CameraActivityWish::Live);

    assert!(!actions.is_empty(), "экран получил факты настроек, как всегда");
    assert!(
        store.snapshot().settings.debug.flight_recorder.is_on(),
        "тумблер остаётся включённым"
    );
    assert_eq!(runtime.clear_flight_recorder_journals(), PostOutcome::Unavailable);
}
