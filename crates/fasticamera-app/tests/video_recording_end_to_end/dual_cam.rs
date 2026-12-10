//! Сквозной хост-тест режима `Dual-Cam` (сессия 09):
//! - одновременный запуск `rear@60 + front@30 (2304×1728 RAW10)` без standby и переход `60 → 30 fps` для `4K30` с возвратом `60 fps` на `Stop`;
//! - запись в 1 файл (решение владельца об отказе от 2 файлов), перемещение/масштаб/свап/форма/зеркало PiP на лету;
//! - холодное переключение `1× ↔ 0.6×` задней камеры, не прерывающее живой поток фронталки (`open_count == 1`);
//! - корректное выключение Dual-Cam с освобождением вторичной камеры (`DualCamPhase::Inactive`).

use std::sync::Arc;
use std::time::Duration;

use camera_contract::dual_cam::DualCamPhase;
use camera_contract::ids::{LensFacing, LensRole};
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomGesture, ZoomRatio};
use camera_core::CameraState;
use fasticamera::video_recording::{ProductVideoRecorder, VideoStopOutcome};
use fasticamera::viewfinder_control::RenderControl;
use render_loop::viewfinder::{DualCamArm, DualCamRenderConfig};
use settings_contract::LockCameraSetting;
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use video_contract::{
    AudioRecordingConfig, DualCamWindowSource, LowSpaceWarningThreshold, NormalizedCoord, PipAspectRatio, PipGeometry,
    PipScale, StabilizationMode, StorageDestination, VideoCameraRole, VideoCodec, VideoColorProfile, VideoDeviceLimits,
    VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason, resolve_video_profile,
};
use video_output::ClockPort;

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, RecordingPlatformBridge};
use super::lens_zoom_flip::start_fake_camera_streaming;

#[test]
fn dual_cam_single_file_live_pip_updates_and_cold_ultrawide_switch_keep_front_streaming() {
    let (camera_services, _fake_control) = start_fake_camera_streaming(60);
    let handle = camera_services.running().expect("engine").handle().clone();

    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(10_000_000_000));

    let mut recorder = ProductVideoRecorder::new(
        bridge,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_camera(handle.clone())
    .with_lock_camera(LockCameraSetting::Off);

    // 1. Включаем Dual-Cam: двигаем/масштабируем/свапаем PiP, затем включаем запись в один файл.
    let initial_pip = PipGeometry::default();
    recorder.enable_dual_cam(initial_pip, false).expect("enable dual_cam");
    let streaming_dual = handle
        .wait_until_status(Duration::from_secs(2), |s| s.dual_cam.phase == DualCamPhase::Streaming)
        .expect("secondary camera must reach Streaming");
    assert_eq!(streaming_dual.dual_cam.open_count, 1);
    assert_eq!(streaming_dual.dual_cam.max_fps, Some(30));
    assert_eq!(
        streaming_dual.dual_cam.configured_size.map(|sz| (sz.width, sz.height)),
        Some((2304, 1728))
    );

    let profile_4k30 = resolve_video_profile(
        &VideoProfileRequest {
            camera: VideoCameraRole::DualCamRearPlusFront,
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            stabilization: StabilizationMode::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    assert_eq!(profile_4k30.capture_fps, VideoFps::Fps30);
    recorder
        .start(
            &profile_4k30,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("start dual-cam recording");
    assert!(matches!(
        handle.status().state,
        CameraState::Streaming { ref stream } if stream.stream.frame_rate.frames_per_second() == 30
    ));
    assert_eq!(handle.status().dual_cam.open_count, 1);
    clock.advance_ms(300);

    // 2. Живое обновление PiP во время записи: перенос, масштаб 42%, свап камер, переход в MatchFrame + зеркало.
    let moved_swapped = PipGeometry {
        aspect: PipAspectRatio::Card3x4,
        center_x: NormalizedCoord::try_new(0.24).unwrap(),
        center_y: NormalizedCoord::try_new(0.76).unwrap(),
        width_fraction: PipScale::try_new(0.42).unwrap(),
        window_source: DualCamWindowSource::RearInPip,
    };
    recorder
        .update_dual_cam_pip(moved_swapped, false)
        .expect("update PiP mid-recording");

    let match_mirrored = PipGeometry {
        aspect: PipAspectRatio::MatchFrame,
        center_x: NormalizedCoord::try_new(0.76).unwrap(),
        center_y: NormalizedCoord::try_new(0.24).unwrap(),
        width_fraction: PipScale::try_new(0.24).unwrap(),
        window_source: DualCamWindowSource::FrontInPip,
    };
    recorder
        .update_dual_cam_pip(match_mirrored, true)
        .expect("update PiP to MatchFrame + mirrored");
    clock.advance_ms(400);

    // 3. Холодная смена 1× -> 0.6× (UltraWide) во время Dual-Cam: вторичная камера НЕ переоткрывается.
    let _ = camera_services.lens_intents().publish(
        LensIntent::without_standby(LensFacing::Back, ZoomRatio::new(0.6).unwrap(), ZoomGesture::Discrete)
            .with_standby(StandbyDemand::KeepNeighbourWarm),
    );
    let ultrawide_status = handle
        .wait_until_status(Duration::from_secs(2), |s| {
            matches!(s.state, CameraState::Streaming { .. })
                && s.lens.active.as_ref().map(|a| a.role) == Some(LensRole::UltraWide)
        })
        .expect("switched primary to UltraWide during Dual-Cam");
    assert_eq!(ultrawide_status.dual_cam.phase, DualCamPhase::Streaming);
    assert_eq!(
        ultrawide_status.dual_cam.open_count, 1,
        "холодная смена задней камеры не должна переоткрывать фронтальную"
    );
    assert!(
        ultrawide_status
            .lens
            .standby
            .slots
            .iter()
            .all(|slot| slot.camera.is_none()),
        "тёплая третья камера обязана быть выключена во время Dual-Cam (бюджет 100 у.е.): {:?}",
        ultrawide_status.lens.standby.slots
    );

    clock.advance_ms(500);
    let stop = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(2))
        .expect("stop dual-cam recording");
    assert!(matches!(stop, VideoStopOutcome::Saved(_)));
    let restored = handle
        .wait_until_status(Duration::from_secs(2), |s| {
            matches!(&s.state, CameraState::Streaming { stream } if stream.stream.frame_rate.frames_per_second() == 60)
        })
        .expect("stop must restore primary stream back to 60 fps");
    assert_eq!(restored.dual_cam.open_count, 1);

    recorder.disable_dual_cam().expect("disable dual_cam");
    let inactive = handle
        .wait_until_status(Duration::from_secs(2), |s| s.dual_cam.phase == DualCamPhase::Inactive)
        .expect("secondary camera must stop after disable");
    assert!(!inactive.dual_cam.requested);

    // Включение и выключение композиции несёт спецификация взвода (`VideoArmSpec::dual_cam`), а не живая команда:
    // взвод записи получил начальную геометрию карточки, а живой канал нёс только правки на ходу.
    let armed_dual_cam = render
        .armed_specs
        .lock()
        .unwrap()
        .last()
        .map(|spec| spec.dual_cam)
        .expect("запись взвела видеопуть");
    assert_eq!(
        armed_dual_cam,
        DualCamArm::RearPlusFront(DualCamRenderConfig {
            enabled: true,
            pip: initial_pip,
            mirror_front_in_output: false,
        })
    );
    let configs = render.dual_cam_configs.lock().unwrap().clone();
    assert_eq!(
        configs,
        vec![
            DualCamRenderConfig {
                enabled: true,
                pip: moved_swapped,
                mirror_front_in_output: false,
            },
            DualCamRenderConfig {
                enabled: true,
                pip: match_mirrored,
                mirror_front_in_output: true,
            },
        ]
    );
}
