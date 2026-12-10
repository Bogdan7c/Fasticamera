//! Защита взвода от недопустимого сочетания «формат записи × режим стабилизации» (решение владельца 10.12.2026:
//! `Horizon` в `4K` — только до `30 к/с`). Правило судит по РАЗРЕШЁННОМУ профилю — тому, что реально запишется.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use camera_contract::ids::LensFacing;
use render_loop::ui_overlay::UiOverlayCommand;
use render_loop::viewfinder::{VideoProbeChainMode, VideoProbeCommand};
use video_contract::{
    StabilizationMode, StabilizationSettings, StabilizationUnavailable, VideoDeviceLimits, VideoFps,
    VideoProfileRequest, VideoResolution, VideoSourceFrame, resolve_video_profile,
};
use video_stabilization::VideoOrientationHint;

use super::arming::{VideoArmFailure, VideoArming};
use super::arming_plan::{ArmLifetime, CameraSetup, DualCamRequest, VideoArmRequest, check_stabilization_fits_format};
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};

fn request_at(
    resolution: VideoResolution,
    fps: VideoFps,
    stabilization: StabilizationMode,
    setup: CameraSetup,
) -> VideoArmRequest {
    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution,
            fps,
            stabilization,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    VideoArmRequest {
        profile,
        stabilization: StabilizationSettings::default(),
        orientation: VideoOrientationHint::from_degrees_cw(90),
        facing: LensFacing::Back,
        dual_cam: DualCamRequest::Off,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        source_frame: VideoSourceFrame::MatchesFile,
        setup,
        lifetime: ArmLifetime::UntilDisarm,
    }
}

const HORIZON_BLOCKED: StabilizationUnavailable = StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K;

#[test]
fn horizon_in_4k_above_30_fps_is_refused_with_its_reason() {
    for fps in [VideoFps::Fps50, VideoFps::Fps60] {
        let request = request_at(
            VideoResolution::Uhd4K,
            fps,
            StabilizationMode::Horizon,
            CameraSetup::VideoMode,
        );
        assert_eq!(
            check_stabilization_fits_format(&request),
            Err(HORIZON_BLOCKED),
            "{fps:?}"
        );
    }
}

#[test]
fn horizon_is_accepted_in_4k_up_to_30_fps_and_in_1080p_at_any_rate() {
    for (resolution, fps) in [
        (VideoResolution::Uhd4K, VideoFps::Fps24),
        (VideoResolution::Uhd4K, VideoFps::Fps30),
        (VideoResolution::P1080, VideoFps::Fps60),
        (VideoResolution::P720, VideoFps::Fps60),
    ] {
        let request = request_at(resolution, fps, StabilizationMode::Horizon, CameraSetup::VideoMode);
        assert_eq!(
            check_stabilization_fits_format(&request),
            Ok(()),
            "{resolution:?} {fps:?}"
        );
    }
}

#[test]
fn other_modes_and_quicktake_pass_even_in_4k60() {
    for mode in [
        StabilizationMode::Off,
        StabilizationMode::Standard,
        StabilizationMode::Action,
    ] {
        let request = request_at(VideoResolution::Uhd4K, VideoFps::Fps60, mode, CameraSetup::VideoMode);
        assert_eq!(check_stabilization_fits_format(&request), Ok(()), "{mode:?}");
    }
    // QuickTake отключает стабилизацию целиком: Horizon в профиле его не касается.
    let quicktake = request_at(
        VideoResolution::Uhd4K,
        VideoFps::Fps60,
        StabilizationMode::Horizon,
        CameraSetup::KeepCurrentStream,
    );
    assert_eq!(check_stabilization_fits_format(&quicktake), Ok(()));
}

/// Управление рендером, которое считает всё, что до него дошло.
#[derive(Default)]
struct CountingRender {
    deliveries: AtomicUsize,
}

impl RenderControl for CountingRender {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        self.deliveries.fetch_add(1, Ordering::SeqCst);
        ControlDelivery::Delivered
    }

    fn ui_overlay(&self, _command: UiOverlayCommand) -> ControlDelivery {
        self.deliveries.fetch_add(1, Ordering::SeqCst);
        ControlDelivery::Delivered
    }

    fn video_probe(&self, _command: VideoProbeCommand) -> ControlDelivery {
        self.deliveries.fetch_add(1, Ordering::SeqCst);
        ControlDelivery::Delivered
    }
}

#[test]
fn arming_refuses_horizon_in_4k60_with_a_typed_failure_before_touching_the_render() {
    let render = Arc::new(CountingRender::default());
    let mut arming = VideoArming::new(Arc::clone(&render) as Arc<dyn RenderControl>);
    let request = request_at(
        VideoResolution::Uhd4K,
        VideoFps::Fps60,
        StabilizationMode::Horizon,
        CameraSetup::VideoMode,
    );

    let outcome = arming.arm(&request);

    assert_eq!(
        outcome,
        Err(VideoArmFailure::StabilizationUnavailableForFormat {
            mode: StabilizationMode::Horizon,
            reason: HORIZON_BLOCKED,
        })
    );
    assert!(!arming.is_armed(), "путь не взведён");
    assert_eq!(
        render.deliveries.load(Ordering::SeqCst),
        0,
        "рендеру ничего не отправлено"
    );
}

#[test]
fn arming_does_not_stop_a_valid_request_at_the_stabilization_guard() {
    // Камеры в этом стенде нет, поэтому валидный запрос упирается в неё, а не в правило стабилизации:
    // ровно то, что отличает «защита сработала» от «взвод прошёл дальше».
    let render = Arc::new(CountingRender::default());
    let mut arming = VideoArming::new(Arc::clone(&render) as Arc<dyn RenderControl>);
    let request = request_at(
        VideoResolution::Uhd4K,
        VideoFps::Fps30,
        StabilizationMode::Horizon,
        CameraSetup::VideoMode,
    );

    let outcome = arming.arm(&request);

    assert!(
        !matches!(outcome, Err(VideoArmFailure::StabilizationUnavailableForFormat { .. })),
        "4K30 + Horizon допустим: {outcome:?}"
    );
}
