//! Общие подставные наблюдения для тестов шагов `video` и `video-budget`: экран, взведённый путь и тик сценария,
//! собранные руками, без телефона и рендера.

use std::sync::Arc;
use std::time::Instant;

use camera_contract::ids::LensFacing;
use camera_contract::zoom::{LensGroup, ZoomCatalog, ZoomRange, ZoomRatio, ZoomStop, ZoomStopKind};
use camera_screen::CameraPresence;
use render_loop::viewfinder::{VideoPathPhase, VideoProbeColorMode, VideoProbeTargetExtent, VideoViewAssistMode};
use settings_contract::VideoSettings;
use shell_contract::clock::MonotonicNanos;
use video_contract::{PipGeometry, VideoColorProfile, VideoFps, VideoResolution};

use super::video_ui_smoke_obs::{ProbeObs, ScreenSlice, TickObs};
use super::video_ui_smoke_view::{PillView, PipView, VideoUiView};
use super::zoom_test_support::quiet_standby;
use super::zoom_views::EngineView;
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::camera_screen_source::{
    ModeKind, PanelKind, Presence, ScreenStateSnapshot, ShutterActivity, ShutterPlacement, ZoomView,
};
use crate::camera_screen_video::VideoIntentCounters;

pub fn snapshot(activity: ShutterActivity, recorder_recording: bool) -> ScreenStateSnapshot {
    ScreenStateSnapshot {
        panel: PanelKind::Closed,
        lock_plaque: Presence::Hidden,
        focus_indicator: Presence::Hidden,
        exposure_steps: 0,
        mode: ModeKind::Video,
        shutter_placement: ShutterPlacement::Visible,
        shutter_activity: activity,
        zoom: ZoomView {
            ratio_milli: 1_000,
            facing: LensFacing::Back,
            wheel_open: false,
            gliding: false,
        },
        safe_area: shell_contract::safe_area::SafeAreaInsets::NONE,
        white: crate::camera_screen_white_view::WhiteView::starting(),
        settings_open: false,
        settings_in_video: false,
        video_recorder_recording: recorder_recording,
        video_recorder_phase: if recorder_recording {
            VideoRecorderPhase::Recording
        } else {
            VideoRecorderPhase::Idle
        },
        video_storage_unavailable: false,
        video_problem_raised: false,
    }
}

pub fn ui_4k60_sdr() -> VideoUiView {
    VideoUiView {
        pill: PillView {
            format_label: "4K · 60".to_owned(),
            effective_resolution: VideoResolution::Uhd4K,
            effective_fps: VideoFps::Fps60,
            fps_clamped_from: None,
            color_tag: None,
            view_assist_active: false,
        },
        pip: PipView {
            enabled: false,
            geometry: PipGeometry::default(),
            center_surface_fraction: None,
        },
        live: VideoSettings {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            color: VideoColorProfile::Sdr8Rec709,
            ..VideoSettings::default()
        },
        page: None,
        frame_center_pt: None,
    }
}

pub fn probe(phase: VideoPathPhase, builds: u64) -> ProbeObs {
    ProbeObs {
        phase,
        path_builds: builds,
        front_doubled_frames: 0,
        color_mode: Some(VideoProbeColorMode::Sdr8),
        extent: Some(VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        }),
        view_assist: VideoViewAssistMode::FlatLog,
        encoder_attached: phase == VideoPathPhase::Recording,
        paused: false,
        frames_composed: 0,
        capture_still: None,
    }
}

pub fn obs(activity: ShutterActivity, recording: bool, probe: ProbeObs, sessions: u64, accepted: u64) -> TickObs {
    let catalog = Arc::new(ZoomCatalog::default());
    TickObs {
        screen: ScreenSlice {
            state: snapshot(activity, recording),
            presence: CameraPresence::Live,
            video: VideoIntentCounters {
                accepted,
                ..VideoIntentCounters::default()
            },
        },
        ui: Some(ui_4k60_sdr()),
        engine: EngineView {
            streaming: true,
            active: None,
            catalog: Arc::clone(&catalog),
            measured_fps: Some(60.0),
            standby: quiet_standby(catalog),
        },
        sessions_configured: sessions,
        stream_fps: Some(60),
        engine_facing: Some(LensFacing::Back),
        probe: Some(probe),
        measure: None,
        clip_uris: Vec::new(),
        still_uris: Vec::new(),
        shows_live: true,
        surface: None,
        now: Instant::now(),
        ts: MonotonicNanos::from_nanos(1),
        boottime_ns: Some(1),
    }
}

pub fn armed_obs() -> TickObs {
    obs(ShutterActivity::Idle, false, probe(VideoPathPhase::Armed, 5), 3, 0)
}

/// Каталог зума с кнопками `1×` и `2×` (цифровой кроп) у задних камер.
pub fn catalog_with_two_x() -> Arc<ZoomCatalog> {
    let stop = |ratio: f32, kind| ZoomStop {
        ratio: ZoomRatio::new(ratio).expect("коэффициент"),
        kind,
    };
    Arc::new(ZoomCatalog {
        back: Some(LensGroup {
            facing: LensFacing::Back,
            lenses: Vec::new(),
            stops: vec![
                stop(1.0, ZoomStopKind::Lens(camera_contract::ids::LensRole::Wide)),
                stop(2.0, ZoomStopKind::DigitalCrop),
            ],
            range: ZoomRange {
                min: ZoomRatio::new(1.0).expect("min"),
                max: ZoomRatio::new(10.0).expect("max"),
            },
        }),
        front: None,
    })
}
