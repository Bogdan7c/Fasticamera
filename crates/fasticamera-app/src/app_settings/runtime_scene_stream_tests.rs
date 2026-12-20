//! Тумблер «RAW Scene» → потоки кадров сцены (sim-04, P7b): желание доходит до порта сразу, а пересборка идущего
//! потока просится только когда настройки закрылись.

use std::sync::{Arc, Mutex, PoisonError};

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_screen::CameraActivityWish;
use settings_contract::{RawSceneSwitch, SettingChange};

use super::runtime_video_tests::{AcceptingRender, RecordingEngine, SharedEngine};
use super::{SettingsRuntime, SettingsWiring};
use crate::flight_recorder::FlightRecorderLink;
use crate::scene_platform::{EnsureOutcome, RawSceneStreamPort, ReconcileOutcome, RestartRequest};
use crate::still_plan_settings::StillPlanSettingsSource;

/// Порт потоков, который записывает всё, что ему сказали, и отвечает по сценарию.
#[derive(Default)]
pub(super) struct RecordingPort {
    wanted: Mutex<Vec<RawSceneSwitch>>,
    reconciles: Mutex<usize>,
    /// Ответы на сверки по порядку; когда кончились — «совпало».
    outcomes: Mutex<Vec<ReconcileOutcome>>,
}

impl RecordingPort {
    pub(super) fn wanted(&self) -> Vec<RawSceneSwitch> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(super) fn reconciles(&self) -> usize {
        *self.reconciles.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RawSceneStreamPort for RecordingPort {
    fn set_wanted(&self, switch: RawSceneSwitch) {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner).push(switch);
    }

    fn reconcile(&self) -> ReconcileOutcome {
        *self.reconciles.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let mut outcomes = self.outcomes.lock().unwrap_or_else(PoisonError::into_inner);
        if outcomes.is_empty() {
            ReconcileOutcome::AlreadyMatches
        } else {
            outcomes.remove(0)
        }
    }

    fn ensure_matches(&self) -> EnsureOutcome {
        EnsureOutcome::AlreadyMatches
    }
}

fn store_pinned(pin: Option<RawSceneSwitch>) -> SettingsStore {
    let config = StoreConfig {
        mode: StoreMode::InMemory,
        launch_pins: LaunchPins {
            raw_scene: pin,
            ..LaunchPins::default()
        },
        ..StoreConfig::default()
    };
    SettingsStore::open(
        std::env::temp_dir().as_path(),
        &config,
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("конфиг верен")
    .store
}

fn runtime_with(store: &SettingsStore, port: &Arc<RecordingPort>) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: Some(Arc::clone(port) as Arc<dyn RawSceneStreamPort>),
    };
    wiring.runtime_for_screen(
        Box::new(SharedEngine(Arc::new(RecordingEngine::default()))),
        Arc::new(AcceptingRender),
    )
}

#[test]
fn the_first_frame_tells_the_streams_what_is_wanted_without_asking_for_a_restart() {
    let port = Arc::new(RecordingPort::default());
    let store = store_pinned(Some(RawSceneSwitch::On));
    let mut runtime = runtime_with(&store, &port);

    runtime.drive(CameraActivityWish::Live);
    runtime.drive(CameraActivityWish::Live);

    assert_eq!(
        port.wanted(),
        [RawSceneSwitch::On],
        "желание сообщено один раз, повтор идемпотентен"
    );
    assert_eq!(
        port.reconciles(),
        0,
        "поток при запуске собирается уже верно: перезапускать нечего"
    );
}

#[test]
fn a_toggle_changed_in_settings_reaches_the_port_at_once_but_the_restart_waits_for_the_close() {
    let port = Arc::new(RecordingPort::default());
    let store = store_pinned(None);
    let mut runtime = runtime_with(&store, &port);
    runtime.drive(CameraActivityWish::Live);
    runtime.drive(CameraActivityWish::PausedForSettings);

    runtime.apply_change(SettingChange::DebugRawScene(RawSceneSwitch::On));
    runtime.drive(CameraActivityWish::PausedForSettings);
    assert_eq!(port.wanted(), [RawSceneSwitch::Off, RawSceneSwitch::On]);
    assert_eq!(port.reconciles(), 0, "человек ещё в настройках: поток не трогаем");

    runtime.drive(CameraActivityWish::Live);
    assert_eq!(port.reconciles(), 1, "настройки закрылись: одна просьба сверить");
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(port.reconciles(), 1, "дальше тишина");
}

#[test]
fn a_restart_the_engine_could_not_take_is_retried_on_the_next_frames_until_it_goes_through() {
    let port = Arc::new(RecordingPort::default());
    *port.outcomes.lock().unwrap() = vec![
        ReconcileOutcome::RestartNotPossible(RestartRequest::QueueFull),
        ReconcileOutcome::RestartNotPossible(RestartRequest::QueueFull),
        ReconcileOutcome::RestartRequested,
    ];
    let store = store_pinned(None);
    let mut runtime = runtime_with(&store, &port);
    runtime.drive(CameraActivityWish::Live);
    runtime.drive(CameraActivityWish::PausedForSettings);

    for _ in 0..5 {
        runtime.drive(CameraActivityWish::Live);
    }

    assert_eq!(port.reconciles(), 3, "две неудачи и успех, потом больше не просим");
}

#[test]
fn a_launch_pin_beats_the_choice_the_port_hears() {
    let port = Arc::new(RecordingPort::default());
    let store = store_pinned(Some(RawSceneSwitch::Off));
    store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On));
    let mut runtime = runtime_with(&store, &port);

    runtime.drive(CameraActivityWish::Live);

    assert_eq!(
        port.wanted(),
        [RawSceneSwitch::Off],
        "закреп запуска сильнее выбора человека"
    );
}

#[test]
fn a_build_without_scene_streams_ignores_the_toggle() {
    let store = store_pinned(None);
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: None,
    };
    let mut runtime = wiring.runtime_for_screen(
        Box::new(SharedEngine(Arc::new(RecordingEngine::default()))),
        Arc::new(AcceptingRender),
    );
    runtime.drive(CameraActivityWish::Live);
    runtime.drive(CameraActivityWish::PausedForSettings);
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(runtime.acknowledged_pause(), Some(camera_core::StreamingPause::Running));
}
