//! Исполнитель настроек и видео «умолчание + быстрый выбор» (решение владельца 09.12.2026):
//! что получает порт движка камеры и что видит экран после перезапуска.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig};
use camera_contract::control::ExposureTime;
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MotionShutterCap, VideoAutoLowLightFps};
use camera_core::StreamingPause;
use camera_core::white::{WhiteFollowSpeed, WhiteResumeRule};
use camera_screen::{CameraActivityWish, ScreenAction};
use render_loop::ui_overlay::UiOverlayCommand;
use settings_contract::{AutoLowLightFpsSetting, MotionShutterCapSetting, Preserve, SettingChange, VideoQuickChoice};
use video_contract::{StabilizationMode, VideoFps, VideoResolution};

use super::delivery::Delivery;
use super::engine_port::EngineSettingsPort;
use super::{SettingsRuntime, SettingsWiring};
use crate::still_plan_settings::StillPlanSettingsSource;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};

/// Порт движка, который записывает команды авто-FPS в темноте (остальное принимает молча).
#[derive(Default)]
pub(super) struct RecordingEngine {
    low_light_fps: Mutex<Vec<VideoAutoLowLightFps>>,
    motion_caps: Mutex<Vec<MotionShutterCap>>,
}

impl RecordingEngine {
    fn last_motion_cap(&self) -> Option<MotionShutterCap> {
        self.motion_caps.lock().expect("замок").last().copied()
    }

    fn last_low_light_fps(&self) -> Option<VideoAutoLowLightFps> {
        self.low_light_fps.lock().expect("замок").last().copied()
    }
}

pub(super) struct SharedEngine(pub(super) Arc<RecordingEngine>);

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
    fn set_streaming_pause(&self, _pause: StreamingPause) -> Delivery {
        Delivery::Accepted
    }
    fn set_video_auto_low_light_fps(&self, mode: VideoAutoLowLightFps) -> Delivery {
        self.0.low_light_fps.lock().expect("замок").push(mode);
        Delivery::Accepted
    }
    fn set_video_motion_shutter_cap(&self, cap: MotionShutterCap) -> Delivery {
        self.0.motion_caps.lock().expect("замок").push(cap);
        Delivery::Accepted
    }
}

/// Рендер, который всё принимает.
pub(super) struct AcceptingRender;

impl RenderControl for AcceptingRender {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn ui_overlay(&self, _command: UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
}

/// Отдельный временный каталог на тест (удаляется в конце).
pub(super) struct TempDirectory(PathBuf);

impl TempDirectory {
    pub(super) fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-runtime-video-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("каталог создан");
        Self(path)
    }
}

impl TempDirectory {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        // Уборка в тестах: оставшийся каталог не ломает другие тесты, поэтому ошибку только печатаем.
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("временный каталог не удалён: {error}");
        }
    }
}

pub(super) fn open_store(path: &Path) -> SettingsStore {
    let config = StoreConfig {
        min_write_interval_ms: 0,
        ..StoreConfig::default()
    };
    SettingsStore::open(path, &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store
}

fn runtime_for(store: &SettingsStore, engine: &Arc<RecordingEngine>) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: None,
    };
    wiring.runtime_for_screen(Box::new(SharedEngine(Arc::clone(engine))), Arc::new(AcceptingRender))
}

#[test]
fn low_light_floor_follows_the_live_fps_down_to_the_engine() {
    let directory = TempDirectory::new("floor");
    let store = open_store(&directory.0);
    let engine = Arc::new(RecordingEngine::default());
    let mut runtime = runtime_for(&store, &engine);

    runtime.apply_change(SettingChange::VideoAutoLowLightFps(AutoLowLightFpsSetting::On));
    let expectations = [
        (VideoFps::Fps60, VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 }),
        (VideoFps::Fps50, VideoAutoLowLightFps::AllowDropTo { floor_fps: 25 }),
        (VideoFps::Fps30, VideoAutoLowLightFps::AllowDropTo { floor_fps: 24 }),
        (VideoFps::Fps24, VideoAutoLowLightFps::Off),
    ];
    for (fps, expected) in expectations {
        runtime.apply_change(SettingChange::VideoQuick(VideoQuickChoice::Fps(fps)));
        runtime.drive(CameraActivityWish::Live);
        assert_eq!(engine.last_low_light_fps(), Some(expected), "{fps:?}");
    }

    runtime.apply_change(SettingChange::VideoAutoLowLightFps(AutoLowLightFpsSetting::Off));
    runtime.apply_change(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps60)));
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(
        engine.last_low_light_fps(),
        Some(VideoAutoLowLightFps::Off),
        "выключено — не снижать"
    );
}

#[test]
fn after_restart_the_screen_gets_restored_video_values_in_the_snapshot_without_a_video_memory_action() {
    let directory = TempDirectory::new("restart");
    {
        let store = open_store(&directory.0);
        let engine = Arc::new(RecordingEngine::default());
        let mut runtime = runtime_for(&store, &engine);
        runtime.apply_change(SettingChange::PreserveVideoFormat(Preserve::Reset));
        runtime.apply_change(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
            VideoResolution::P1080,
        )));
        runtime.apply_change(SettingChange::VideoQuick(VideoQuickChoice::Resolution(
            VideoResolution::Uhd4K,
        )));
        assert_eq!(
            runtime.video_settings().resolution,
            VideoResolution::Uhd4K,
            "в сессии — живой выбор"
        );
    }

    let store = open_store(&directory.0);
    let engine = Arc::new(RecordingEngine::default());
    let mut runtime = runtime_for(&store, &engine);
    let actions = runtime.drive(CameraActivityWish::Live);
    let facts = actions
        .iter()
        .find_map(|action| match action {
            ScreenAction::SettingsFactsChanged(snapshot) => Some(Arc::clone(snapshot)),
            _ => None,
        })
        .expect("экран получил снимок");
    assert_eq!(
        facts.settings.video.resolution,
        VideoResolution::P1080,
        "Reset: запуск с умолчания"
    );
    assert_eq!(runtime.video_settings().resolution, VideoResolution::P1080);
}

#[test]
fn stabilization_mode_reaches_the_engine_as_the_motion_shutter_cap() {
    let directory = TempDirectory::new("motion-cap");
    let store = open_store(&directory.0);
    let engine = Arc::new(RecordingEngine::default());
    let mut runtime = runtime_for(&store, &engine);

    // Умолчание — Standard: потолка нет, но движок о нём знает явно (а не «молчанием»).
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(engine.last_motion_cap(), Some(MotionShutterCap::Off));

    let expectations = [
        (StabilizationMode::Action, MotionShutterCap::ACTION_AND_HORIZON),
        (StabilizationMode::Horizon, MotionShutterCap::ACTION_AND_HORIZON),
        (StabilizationMode::Standard, MotionShutterCap::Off),
        (StabilizationMode::Action, MotionShutterCap::ACTION_AND_HORIZON),
        (StabilizationMode::Off, MotionShutterCap::Off),
    ];
    for (mode, expected) in expectations {
        runtime.apply_change(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(mode)));
        runtime.drive(CameraActivityWish::Live);
        assert_eq!(engine.last_motion_cap(), Some(expected), "{mode:?}");
    }
    assert_eq!(
        runtime.counters().video_motion_shutter_cap.accepted,
        5,
        "доставка только при смене потолка: Action → Horizon потолок тот же и движку не шлётся"
    );
}

#[test]
fn the_off_setting_keeps_the_cap_off_even_in_action_and_turning_it_back_on_restores_the_cap() {
    let directory = TempDirectory::new("motion-cap-off");
    let store = open_store(&directory.0);
    let engine = Arc::new(RecordingEngine::default());
    let mut runtime = runtime_for(&store, &engine);

    runtime.apply_change(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
        StabilizationMode::Action,
    )));
    runtime.apply_change(SettingChange::VideoMotionShutterCap(MotionShutterCapSetting::Off));
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(engine.last_motion_cap(), Some(MotionShutterCap::Off));

    runtime.apply_change(SettingChange::VideoMotionShutterCap(
        MotionShutterCapSetting::OnForActionAndHorizon,
    ));
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(engine.last_motion_cap(), Some(MotionShutterCap::ACTION_AND_HORIZON));
}
