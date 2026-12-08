//! Сквозной хост-тест политики `LockCameraSetting::On` во время видеозаписи:
//! запрет смены задней линзы, разрешение `back ↔ front` и снятие блокировки при остановке.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::ids::{LensFacing, LensRole};
use camera_contract::zoom::{LensIntent, StandbyDemand, VideoLensLockPolicy, ZoomGesture, ZoomRatio};
use camera_core::CameraState;
use camera_core::standby_status::StandbySlotState;
use camera_screen::{CameraFacts, CameraPresence, CameraScreen, ScreenAction, ScreenConfig};
use fasticamera::camera_screen_lens_facts::LensFactsBuilder;
use fasticamera::video_recording::{ProductVideoRecorder, VideoStopOutcome};
use fasticamera::viewfinder_control::RenderControl;
use render_loop::viewfinder::VideoProbeChainMode;
use settings_contract::LockCameraSetting;
use shell_contract::clock::MonotonicNanos;
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, StorageDestination, VideoFps, VideoResolution, VideoStopReason,
};

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform};
use super::lens_zoom_flip::{start_fake_camera_streaming, video_profile};

#[test]
fn lock_camera_on_blocks_rear_lens_switch_allows_flip_and_unlocks_on_stop() {
    let (camera_services, _control) = start_fake_camera_streaming(60);
    let camera = camera_services.running().expect("running").handle().clone();

    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(super::fakes::RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(2_000_000_000));

    let mut recorder = ProductVideoRecorder::new(
        bridge,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        clock,
    )
    .with_camera(camera.clone())
    .with_lock_camera(LockCameraSetting::On);

    let profile = video_profile(VideoResolution::Uhd4K, VideoFps::Fps60);
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("start locked recording");

    let wait = Duration::from_secs(2);
    let locked_status = camera
        .wait_until_status(wait, |s| s.lens.rear_lens_locked)
        .expect("rear_lens_locked must become true");
    assert_eq!(locked_status.lens.video_lens_lock, VideoLensLockPolicy::LockRearLens);

    // 1. camera-screen видит rear_lens_locked=true и отклоняет тап на 0.6× как RearLensLocked.
    let mut facts_builder = LensFactsBuilder::default();
    let lens_facts = facts_builder.facts_of(&locked_status.lens);
    assert!(lens_facts.rear_lens_locked);
    let mut screen = CameraScreen::new(
        ScreenConfig::default(),
        ui_kit::tokens::UiKitTokens::default(),
        ui_core::time::MotionPreference::Full,
    )
    .expect("screen");
    screen.handle_action(ScreenAction::SurfaceResized(shell_contract::surface::SurfaceSize {
        width_px: 1080,
        height_px: 2400,
    }));
    screen.handle_action(ScreenAction::CameraFactsChanged(CameraFacts {
        presence: CameraPresence::Live,
        lens: lens_facts,
        ..CameraFacts::STARTING
    }));
    let _ = screen.drain_effects();
    screen.handle_action(ScreenAction::ZoomStopTapped {
        stop: 0,
        at: MonotonicNanos::from_nanos(100_000_000),
    });
    assert!(
        screen.diagnostics().actions_rejected >= 1,
        "тап на 0.6× обязан быть отклонён при LockCamera=On"
    );
    assert!(screen.drain_effects().is_empty());

    // 2. Прямое намерение движку на 0.6× также отвергается и увеличивает lens_locked_rejections.
    let rej_before = locked_status.lens.counters.lens_locked_rejections;
    camera_services.lens_intents().publish(LensIntent {
        facing: LensFacing::Back,
        ratio: ZoomRatio::new(0.6).expect("0.6"),
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::KeepNeighbourWarm,
    });
    let after_reject = camera
        .wait_until_status(wait, |s| s.lens.counters.lens_locked_rejections > rej_before)
        .expect("locked rejection counter must increment");
    assert_eq!(after_reject.lens.active.as_ref().map(|a| a.role), Some(LensRole::Wide));
    assert!(
        after_reject.lens.standby.slots.iter().all(|slot| !matches!(
            slot.state,
            StandbySlotState::Ready | StandbySlotState::Warming | StandbySlotState::Opening
        )),
        "standby должен оставаться закрытым: {:?}",
        after_reject.lens.standby
    );

    // 3. Переворот back -> front разрешён даже при LockCamera=On (`A3`).
    let rejected_before_flip = screen.diagnostics().actions_rejected;
    screen.handle_action(ScreenAction::FlipCameraRequested {
        at: MonotonicNanos::from_nanos(200_000_000),
    });
    assert_eq!(screen.diagnostics().actions_rejected, rejected_before_flip);
    camera_services.lens_intents().publish(LensIntent {
        facing: LensFacing::Front,
        ratio: ZoomRatio::ONE,
        gesture: ZoomGesture::Discrete,
        standby: StandbyDemand::NotNeeded,
    });
    let flipped = camera
        .wait_until_status(
            wait,
            |s| matches!(&s.state, CameraState::Streaming { stream } if stream.stream.camera.as_str() == "1"),
        )
        .expect("front flip must succeed even with LockCamera=On");
    assert_eq!(flipped.lens.active.as_ref().map(|a| a.facing), Some(LensFacing::Front));

    // 4. Остановка записи снимает LockRearLens.
    let stop = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(2))
        .expect("finalize");
    assert!(matches!(stop, VideoStopOutcome::Saved(_)));
    let unlocked = camera
        .wait_until_status(wait, |s| !s.lens.rear_lens_locked)
        .expect("unlock after stop");
    assert_eq!(unlocked.lens.video_lens_lock, VideoLensLockPolicy::Unlocked);
}
