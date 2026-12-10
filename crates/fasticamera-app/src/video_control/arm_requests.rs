//! Сборка запросов взвода из контекста экрана (D1, пакет P2): превью режима `VIDEO` и разовая запись QuickTake.
//!
//! Чистые функции: профиль уже разрешён ([`super::driver`] знает лимиты устройства), здесь только решения
//! «какая камера, какая стабилизация, какой `Dual-Cam`».

use camera_contract::ids::LensFacing;
use camera_contract::stream::TargetFrameRate;
use render_loop::viewfinder::{DualCamRenderConfig, VideoProbeChainMode};
use settings_contract::FrontMirror;
use video_contract::{
    ResolvedVideoProfile, StabilizationMode, StabilizationSettings, VideoCaptureFacing, VideoFps, VideoSourceFrame,
};
use video_stabilization::VideoOrientationHint;

use crate::camera_screen_video::VideoPortContext;
use crate::video_recording::arming_plan::video_fps_of_stream;
use crate::video_recording::{ArmLifetime, CameraSetup, DualCamRequest, VideoArmRequest};

/// Почему разовую запись QuickTake взвести нельзя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QuickTakeArmError {
    /// Камера не идёт потоком: частоты фото-потока нет.
    #[error("камера не идёт потоком: частоты превью фото нет")]
    CameraNotStreaming,
    /// Частота фото-потока не совпадает ни с одной частотой файла.
    #[error("частоты фото-потока {fps} к/с нет среди частот файла")]
    UnsupportedStreamRate { fps: u32 },
}

/// Взвод превью режима `VIDEO` под настройки и сторону камеры экрана.
pub fn preview_arm_request(context: &VideoPortContext, profile: ResolvedVideoProfile) -> VideoArmRequest {
    let settings = &context.settings;
    VideoArmRequest {
        profile,
        stabilization: settings.stabilization,
        orientation: VideoOrientationHint::from_degrees_cw(context.orientation_degrees),
        facing: context.facing,
        dual_cam: if settings.dual_cam.enabled.is_enabled() {
            DualCamRequest::RearPlusFront(DualCamRenderConfig {
                enabled: true,
                pip: settings.dual_cam.pip,
                mirror_front_in_output: context.front_mirror == FrontMirror::LikePreview,
            })
        } else {
            DualCamRequest::Off
        },
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        // Превью видеорежима — ровно кадр файла: окна внутри кадра нет.
        source_frame: VideoSourceFrame::MatchesFile,
        setup: CameraSetup::VideoMode,
        lifetime: ArmLifetime::UntilDisarm,
    }
}

/// Частота файла QuickTake — частота текущего фото-потока (ни перенастройки, ни скачка, решение владельца Q4).
pub fn quicktake_fps(stream_rate: Option<TargetFrameRate>) -> Result<VideoFps, QuickTakeArmError> {
    let rate = stream_rate.ok_or(QuickTakeArmError::CameraNotStreaming)?;
    video_fps_of_stream(rate).ok_or(QuickTakeArmError::UnsupportedStreamRate {
        fps: rate.frames_per_second(),
    })
}

/// Разовый взвод QuickTake из `PHOTO`: ровно текущий поток фото, без стабилизации, одной камерой.
pub fn quicktake_arm_request(context: &VideoPortContext, profile: ResolvedVideoProfile) -> VideoArmRequest {
    VideoArmRequest {
        profile: ResolvedVideoProfile {
            stabilization: StabilizationMode::Off,
            ..profile
        },
        stabilization: StabilizationSettings {
            mode: StabilizationMode::Off,
            ..context.settings.stabilization
        },
        orientation: VideoOrientationHint::from_degrees_cw(context.orientation_degrees),
        facing: context.facing,
        dual_cam: DualCamRequest::Off,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        // Превью фото уже на экране: цепочка выдаёт его кадр, файл берёт из него окно `16:9` (маска на экране).
        source_frame: context.photo_source_frame,
        setup: CameraSetup::KeepCurrentStream,
        lifetime: ArmLifetime::UntilRecordingStops,
    }
}

/// Сторона съёмки для выбора роли камеры профиля (`VideoCameraRole::for_video_capture` — единственное место,
/// где роль выбирается из `Dual-Cam` и стороны).
pub const fn capture_facing_of(facing: LensFacing) -> VideoCaptureFacing {
    match facing {
        LensFacing::Front => VideoCaptureFacing::Front,
        LensFacing::Back | LensFacing::External => VideoCaptureFacing::Rear,
    }
}

#[cfg(test)]
mod tests {
    use video_contract::{
        PhotoFrameShape, VideoDeviceLimits, VideoProfileRequest, VideoSourceFrame, resolve_video_profile,
    };

    use super::*;

    fn profile() -> ResolvedVideoProfile {
        resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447())
    }

    #[test]
    fn quicktake_request_takes_the_frame_of_the_photo_preview_on_the_screen() {
        let context = VideoPortContext {
            photo_source_frame: VideoSourceFrame::PhotoFrame(PhotoFrameShape::Square),
            ..VideoPortContext::default()
        };
        assert_eq!(
            quicktake_arm_request(&context, profile()).source_frame,
            VideoSourceFrame::PhotoFrame(PhotoFrameShape::Square)
        );
    }

    #[test]
    fn video_mode_preview_request_is_the_file_frame_whatever_the_photo_aspect_is() {
        let context = VideoPortContext {
            photo_source_frame: VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree),
            ..VideoPortContext::default()
        };
        assert_eq!(
            preview_arm_request(&context, profile()).source_frame,
            VideoSourceFrame::MatchesFile
        );
    }
}
