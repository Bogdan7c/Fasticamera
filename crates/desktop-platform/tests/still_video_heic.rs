//! Фото во время видео на ПК: настоящий путь приложения `start_video_still` с кодерами настольной сборки.
//! Подставлен только рендер, отвечающий готовой картинкой.
//!
//! Только ПК: на Android этот crate пустой.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение — способ сообщить о провале"
)]

mod still_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use desktop_platform::still::heif_config::DesktopStillConfig;
use desktop_platform::stubs::media_store::DesktopMediaStore;
use desktop_platform::stubs::still_encoders::{DesktopHeifEncoder, DesktopJpegCompressor};
use fasticamera::video_recording::{
    VideoStillFormatChoice, VideoStillPlatformServices, VideoStillShot, start_video_still,
};
use fasticamera::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use render_loop::ui_overlay::UiOverlayCommand;
use render_loop::viewfinder::{VideoProbeCommand, VideoStillCaptureResult, VideoStillKind, VideoStillPixels};
use still_support::heic::{HEIGHT, WIDTH, assert_quadrants_rotated_clockwise, quadrant_rgba, read_heic};
use still_support::{TestDir, journal};

/// Рендер, отвечающий на видеофото картинкой из четырёх четвертей.
struct QuadrantRender;

impl RenderControl for QuadrantRender {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::Delivered
    }

    fn ui_overlay(&self, _command: UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }

    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        if let VideoProbeCommand::CaptureVideoStill(request) = command {
            let _delivery = request.responder.send(Ok(VideoStillCaptureResult {
                kind: VideoStillKind::Jpeg,
                width: WIDTH,
                height: HEIGHT,
                pixels: VideoStillPixels::owned_rgba8(WIDTH, HEIGHT, quadrant_rgba()).unwrap(),
                sensor_timestamp_nanos: 5,
                sequence: 1,
            }));
        }
        ControlDelivery::Delivered
    }
}

#[test]
fn a_heif_video_still_is_a_real_heic_turned_like_the_recording() {
    let dir = TestDir::new("video-heic");
    let photos = dir.path().join("photos");
    let journal = journal(&dir);
    let services = VideoStillPlatformServices {
        media_store: Arc::new(DesktopMediaStore::new(photos.clone(), journal.clone())),
        heif: Arc::new(DesktopHeifEncoder::new(journal.clone(), DesktopStillConfig::default())),
        jpeg: Arc::new(DesktopJpegCompressor::new(journal)),
    };
    let render: Arc<dyn RenderControl> = Arc::new(QuadrantRender);
    let shot = VideoStillShot {
        width: WIDTH,
        height: HEIGHT,
        rotation_degrees: 90,
        requested_at: Instant::now(),
    };

    let outcome = start_video_still(&services, &render, VideoStillFormatChoice::Heif, shot)
        .unwrap()
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .unwrap();

    assert!(outcome.uri.ends_with("_VID.HEIC"), "{}", outcome.uri);
    let path = outcome.uri.strip_prefix("file://").unwrap_or(&outcome.uri);
    let heic = read_heic(std::path::Path::new(path));
    assert!(heic.info.contains("angle (ccw): 270"), "{}", heic.info);
    assert_quadrants_rotated_clockwise(&heic);
}
