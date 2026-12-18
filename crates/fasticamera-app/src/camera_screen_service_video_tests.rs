//! Тесты владельца службы видеозаписи в сервисе экрана: служба одна на приложение, переустановка экрана
//! подключает свежий экран к ней же, а прежний экран отключается.

use std::cell::Cell;
use std::sync::Arc;

use camera_screen::{VideoCommandSubmission, VideoScreenIntent, VideoSubmitRejection};
use shell_contract::commands::{CommandOutcome, FrameRate, FrameRateOutcome, ScreenWake, ShellCommands};
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticRealizationKind, HapticsService};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoOutputTarget, VideoRecorderFailure, VideoRecorderService, VideoRecorderSession,
    VideoRecorderSpec,
};
use video_contract::{TorchVideoMode, VideoDeviceLimits};

use super::*;
use crate::gpu_services::{RenderObservation, RenderStatusSource};
use crate::video_recording::{ProductVideoRecorder, SystemBoottimeClock};
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};

struct StubPlatform;

impl VideoRecorderService for StubPlatform {
    fn has_audio_permission(&self) -> bool {
        true
    }
    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        Ok(50_000_000_000)
    }
    fn open(&self, _spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        Err(VideoRecorderFailure::Platform {
            reason: "кодер в этом тесте не нужен".into(),
        })
    }
    fn start_foreground_service(&self, _mic_usage: ForegroundMicUsage) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn stop_foreground_service(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

impl ShellCommands for StubPlatform {
    fn request_camera_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn set_preferred_frame_rate(&self, _rate: FrameRate) -> FrameRateOutcome {
        FrameRateOutcome::Applied
    }
    fn open_system_gallery(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn keep_screen_on(&self, _wake: ScreenWake) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

impl HapticsService for StubPlatform {
    fn play(&self, _pattern: HapticPattern) -> HapticOutcome {
        HapticOutcome::Queued(HapticRealizationKind::Waveform)
    }
}

impl ShutterSoundService for StubPlatform {
    fn play_shutter_sound(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

struct StubRender;

impl RenderControl for StubRender {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
}

impl RenderStatusSource for StubRender {
    fn observe(&self) -> RenderObservation {
        RenderObservation::Unavailable {
            reason: "заглушка".into(),
        }
    }
}

fn stub_driver() -> VideoRecorderDriver {
    let platform = Arc::new(StubPlatform);
    let render = Arc::new(StubRender);
    let recorder = ProductVideoRecorder::new(
        Arc::clone(&platform) as Arc<dyn VideoRecorderService>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        platform as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::new(SystemBoottimeClock),
    );
    VideoRecorderDriver::new(recorder, render, VideoDeviceLimits::oneplus_cph2447())
}

fn torch() -> VideoScreenIntent {
    VideoScreenIntent::SetTorch(TorchVideoMode::Auto)
}

#[test]
fn without_recorder_service_there_is_no_port_and_no_retry() {
    let mut link = ScreenVideoLink::new();
    let builds = Cell::new(0);
    for _ in 0..2 {
        let port = link.attach_screen_with(
            || {
                builds.set(builds.get() + 1);
                None
            },
            None,
        );
        assert!(port.is_none(), "видеозаписи нет — порта нет");
    }
    assert_eq!(
        builds.get(),
        1,
        "отсутствие службы записи запоминается, драйвер не собирается заново"
    );
    assert_eq!(link.recording_state(), video_contract::RecordingState::Idle);
}

#[test]
fn reinstall_attaches_the_same_service_and_detaches_the_previous_screen() {
    let mut link = ScreenVideoLink::new();
    let builds = Cell::new(0);
    let build = || {
        builds.set(builds.get() + 1);
        Some(stub_driver())
    };
    let mut first = link.attach_screen_with(build, None).expect("первый экран");
    let mut second = link.attach_screen_with(build, None).expect("свежий экран");
    assert_eq!(builds.get(), 1, "одна служба (один рекордер) на приложение");

    let context = VideoPortContext::default();
    assert_eq!(
        first.submit(torch(), &context),
        VideoCommandSubmission::Rejected {
            reason: VideoSubmitRejection::ScreenDetached
        },
        "прежний экран больше не командует рекордером"
    );
    assert!(matches!(
        second.submit(torch(), &context),
        VideoCommandSubmission::Submitted { .. }
    ));
}

#[test]
fn the_initial_context_carries_the_raw_scene_switch_from_the_settings_snapshot() {
    use crate::still_plan_settings::StillPlanSettingsSource;
    use settings_contract::{RawSceneSwitch, SettingChange};

    let store = app_config::SettingsStore::open(
        std::env::temp_dir().as_path(),
        &app_config::StoreConfig {
            mode: app_config::StoreMode::InMemory,
            ..app_config::StoreConfig::default()
        },
        app_config::LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("настройки в памяти")
    .store;
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: None,
    };
    assert_eq!(
        initial_context(Some(&wiring)).raw_scene,
        RawSceneSwitch::Off,
        "по умолчанию видео пишется как обычно"
    );
    assert_eq!(
        initial_context(None).raw_scene,
        RawSceneSwitch::Off,
        "без настроек сцены нет"
    );

    store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On));

    assert_eq!(
        initial_context(Some(&wiring)).raw_scene,
        RawSceneSwitch::On,
        "включённый тумблер доходит до службы видео с первого контекста"
    );
}

#[test]
fn the_initial_context_takes_the_launch_pin_over_the_chosen_raw_scene_switch() {
    use crate::still_plan_settings::StillPlanSettingsSource;
    use settings_contract::RawSceneSwitch;

    let store_with_pin = |pin: RawSceneSwitch| {
        app_config::SettingsStore::open(
            std::env::temp_dir().as_path(),
            &app_config::StoreConfig {
                mode: app_config::StoreMode::InMemory,
                launch_pins: app_config::LaunchPins {
                    raw_scene: Some(pin),
                    ..app_config::LaunchPins::default()
                },
                ..app_config::StoreConfig::default()
            },
            app_config::LegacyWhiteSource::UnavailableThisRun,
        )
        .expect("настройки в памяти")
        .store
    };
    let wiring_over = |store: app_config::SettingsStore| SettingsWiring {
        store,
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: None,
    };

    let pinned_on = wiring_over(store_with_pin(RawSceneSwitch::On));
    assert_eq!(
        pinned_on.store.snapshot().settings.debug.raw_scene,
        RawSceneSwitch::Off,
        "выбор человека — выключено"
    );
    assert_eq!(
        initial_context(Some(&pinned_on)).raw_scene,
        RawSceneSwitch::On,
        "закреп запуска доходит до службы видео"
    );

    let pinned_off = wiring_over(store_with_pin(RawSceneSwitch::Off));
    pinned_off
        .store
        .apply(settings_contract::SettingChange::DebugRawScene(RawSceneSwitch::On));
    assert_eq!(
        initial_context(Some(&pinned_off)).raw_scene,
        RawSceneSwitch::Off,
        "закреп off прячет включённый человеком тумблер"
    );
}
