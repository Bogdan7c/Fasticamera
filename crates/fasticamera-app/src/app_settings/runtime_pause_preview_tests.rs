//! Пауза превью ради раздачи (FR106) в исполнителе настроек: желание экрана `PausedForSharing` доходит до движка как
//! тёплая пауза РОВНО один раз на каждый переход, отказ очереди повторяется, пауза «ради страницы» и «ради раздачи»
//! не сбрасывают друг друга, отложенный перезапуск потока сцены не теряется, а экрану уходит ДЕЙСТВУЮЩЕЕ положение
//! тумблера (закреп запуска сильнее выбора человека).

use std::sync::{Arc, Mutex, PoisonError};

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_contract::control::ExposureTime;
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MotionShutterCap, VideoAutoLowLightFps};
use camera_core::StreamingPause;
use camera_core::white::{WhiteFollowSpeed, WhiteResumeRule};
use camera_screen::{CameraActivityWish, ScreenAction};
use settings_contract::{PausePreviewSwitch, RawSceneSwitch, SettingChange};

use super::delivery::Delivery;
use super::engine_port::EngineSettingsPort;
use super::runtime_scene_stream_tests::RecordingPort;
use super::runtime_video_tests::AcceptingRender;
use super::{SettingsRuntime, SettingsWiring};
use crate::flight_recorder::FlightRecorderLink;
use crate::scene_platform::RawSceneStreamPort;
use crate::still_plan_settings::StillPlanSettingsSource;

/// Движок, который записывает команды паузы и отвечает на них заданным итогом.
struct PauseRecordingEngine {
    pauses: Mutex<Vec<StreamingPause>>,
    answer: Mutex<Delivery>,
}

impl PauseRecordingEngine {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pauses: Mutex::default(),
            answer: Mutex::new(Delivery::Accepted),
        })
    }

    fn pauses(&self) -> Vec<StreamingPause> {
        self.pauses.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn answer_with(&self, answer: Delivery) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = answer;
    }
}

struct SharedEngine(Arc<PauseRecordingEngine>);

impl EngineSettingsPort for SharedEngine {
    fn set_flicker_protection(&self, _setting: FlickerProtectionSetting) -> Delivery {
        Delivery::Accepted
    }
    fn set_low_light_priority(&self, _priority: LowLightPriority) -> Delivery {
        Delivery::Accepted
    }
    fn set_photo_auto_max_shutter(&self, _max_shutter: ExposureTime) -> Delivery {
        Delivery::Accepted
    }
    fn set_white_resume_rule(&self, _rule: WhiteResumeRule) -> Delivery {
        Delivery::Accepted
    }
    fn set_white_follow_speed(&self, _speed: WhiteFollowSpeed) -> Delivery {
        Delivery::Accepted
    }
    fn set_streaming_pause(&self, pause: StreamingPause) -> Delivery {
        self.0.pauses.lock().unwrap_or_else(PoisonError::into_inner).push(pause);
        *self.0.answer.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn set_video_auto_low_light_fps(&self, _mode: VideoAutoLowLightFps) -> Delivery {
        Delivery::Accepted
    }
    fn set_video_motion_shutter_cap(&self, _cap: MotionShutterCap) -> Delivery {
        Delivery::Accepted
    }
}

fn store_with_pin(pin: Option<PausePreviewSwitch>) -> SettingsStore {
    let config = StoreConfig {
        mode: StoreMode::InMemory,
        launch_pins: LaunchPins {
            pause_preview: pin,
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

fn runtime_over(
    store: &SettingsStore,
    engine: &Arc<PauseRecordingEngine>,
    port: Option<&Arc<RecordingPort>>,
) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: port.map(|port| Arc::clone(port) as Arc<dyn RawSceneStreamPort>),
    };
    wiring.runtime_for_screen(Box::new(SharedEngine(Arc::clone(engine))), Arc::new(AcceptingRender))
}

fn facts_about_pause_preview(actions: &[ScreenAction]) -> Vec<PausePreviewSwitch> {
    actions
        .iter()
        .filter_map(|action| match action {
            ScreenAction::PausePreviewFactChanged(switch) => Some(*switch),
            _ => None,
        })
        .collect()
}

#[test]
fn a_sharing_pause_reaches_the_engine_once_per_transition_in_both_directions() {
    let engine = PauseRecordingEngine::new();
    let mut runtime = runtime_over(&store_with_pin(None), &engine, None);

    runtime.drive(CameraActivityWish::Live);
    for _ in 0..3 {
        runtime.drive(CameraActivityWish::PausedForSharing);
    }
    assert_eq!(
        engine.pauses(),
        [StreamingPause::Running, StreamingPause::Paused],
        "пауза ради раздачи — тёплая пауза движка, и один раз"
    );
    assert_eq!(runtime.acknowledged_pause(), Some(StreamingPause::Paused));

    for _ in 0..3 {
        runtime.drive(CameraActivityWish::Live);
    }
    assert_eq!(
        engine.pauses(),
        [StreamingPause::Running, StreamingPause::Paused, StreamingPause::Running],
        "снятие — тоже один раз"
    );
}

#[test]
fn a_refused_pause_command_is_retried_every_frame_until_the_engine_takes_it() {
    let engine = PauseRecordingEngine::new();
    let mut runtime = runtime_over(&store_with_pin(None), &engine, None);
    runtime.drive(CameraActivityWish::Live);

    engine.answer_with(Delivery::QueueFull);
    for _ in 0..3 {
        runtime.drive(CameraActivityWish::PausedForSharing);
    }
    let refused = engine
        .pauses()
        .iter()
        .filter(|pause| **pause == StreamingPause::Paused)
        .count();
    assert_eq!(refused, 3, "очередь полна: повтор на каждом кадре");
    assert_eq!(
        runtime.acknowledged_pause(),
        Some(StreamingPause::Running),
        "отказ принятым не считается"
    );

    engine.answer_with(Delivery::Accepted);
    runtime.drive(CameraActivityWish::PausedForSharing);
    let taken = engine.pauses().len();
    for _ in 0..3 {
        runtime.drive(CameraActivityWish::PausedForSharing);
    }
    assert_eq!(engine.pauses().len(), taken, "принятое больше не шлётся");
    assert_eq!(runtime.acknowledged_pause(), Some(StreamingPause::Paused));
}

#[test]
fn the_pause_stays_when_one_of_the_two_reasons_goes_away() {
    let engine = PauseRecordingEngine::new();
    let mut runtime = runtime_over(&store_with_pin(None), &engine, None);
    runtime.drive(CameraActivityWish::Live);

    // Страница открылась под раздачей, потом закрылась, раздача осталась: ни одной команды «снять паузу».
    runtime.drive(CameraActivityWish::PausedForSharing);
    runtime.drive(CameraActivityWish::PausedForSettings);
    runtime.drive(CameraActivityWish::PausedForSharing);
    assert_eq!(
        engine.pauses(),
        [StreamingPause::Running, StreamingPause::Paused],
        "смена причины паузы не снимает её"
    );
}

#[test]
fn closing_settings_under_sharing_does_not_restart_the_scene_stream_and_the_restart_is_not_lost() {
    let engine = PauseRecordingEngine::new();
    let port = Arc::new(RecordingPort::default());
    let store = store_with_pin(None);
    let mut runtime = runtime_over(&store, &engine, Some(&port));
    runtime.drive(CameraActivityWish::Live);
    // Человек в настройках включил «RAW Scene»: перезапуск потока ждёт, когда камера снова оживёт.
    runtime.drive(CameraActivityWish::PausedForSettings);
    runtime.apply_change(SettingChange::DebugRawScene(RawSceneSwitch::On));
    runtime.drive(CameraActivityWish::PausedForSettings);

    // Настройки закрылись, а раздача держит камеру на паузе: ни «Running», ни перезапуска потока (он оживил бы камеру).
    for _ in 0..4 {
        runtime.drive(CameraActivityWish::PausedForSharing);
    }
    assert_eq!(engine.pauses(), [StreamingPause::Running, StreamingPause::Paused]);
    assert_eq!(
        port.reconciles(),
        0,
        "камера на паузе: поток не перезапускается каждый кадр и вообще не трогается"
    );

    // Раздачу выключили: камера оживает, и ровно ОДНА сверка потока уходит следом — отложенный перезапуск не потерян.
    for _ in 0..3 {
        runtime.drive(CameraActivityWish::Live);
    }
    assert_eq!(engine.pauses().last(), Some(&StreamingPause::Running));
    assert_eq!(port.reconciles(), 1, "одна просьба сверить после конца паузы");
}

#[test]
fn the_screen_is_told_the_effective_switch_once_and_a_new_screen_is_told_again() {
    let engine = PauseRecordingEngine::new();
    let store = store_with_pin(None);
    let mut first = runtime_over(&store, &engine, None);

    let facts_first = facts_about_pause_preview(&first.drive(CameraActivityWish::Live));
    let facts_again = facts_about_pause_preview(&first.drive(CameraActivityWish::Live));
    assert_eq!(
        facts_first,
        [PausePreviewSwitch::On],
        "умолчание «включено» сообщено на первом кадре"
    );
    assert!(facts_again.is_empty(), "повтор экрану не шлётся");

    first.apply_change(SettingChange::DebugPausePreview(PausePreviewSwitch::Off));
    assert_eq!(
        facts_about_pause_preview(&first.drive(CameraActivityWish::Live)),
        [PausePreviewSwitch::Off],
        "смена выбора доходит до экрана"
    );

    let mut second = runtime_over(&store, &engine, None);
    assert_eq!(
        facts_about_pause_preview(&second.drive(CameraActivityWish::Live)),
        [PausePreviewSwitch::Off],
        "новый экран получает текущее значение сам"
    );
}

#[test]
fn a_launch_pin_beats_the_choice_the_screen_hears_in_both_directions() {
    for (pin, chosen) in [
        (PausePreviewSwitch::Off, PausePreviewSwitch::On),
        (PausePreviewSwitch::On, PausePreviewSwitch::Off),
    ] {
        let store = store_with_pin(Some(pin));
        store.apply(SettingChange::DebugPausePreview(chosen));
        let mut runtime = runtime_over(&store, &PauseRecordingEngine::new(), None);

        let facts = facts_about_pause_preview(&runtime.drive(CameraActivityWish::Live));

        assert_eq!(facts, [pin], "закреп {pin:?} сильнее выбора {chosen:?}");
    }
}
