//! Единое правило «какую частоту кадров реально отдаёт выбранная камера» и выбор роли камеры для видео.
//!
//! Здесь живёт ОДИН источник правды для честного отката FPS: им пользуются и резолвер
//! [`crate::resolve_video_profile`] (приложение, запись), и экран (`camera-screen`, верхняя плашка),
//! чтобы подпись на экране и реальный файл никогда не расходились.

use crate::bitrate::VideoDeviceLimits;
use crate::dual_cam::DualCamToggle;
use crate::format::VideoFps;
use crate::resolve::{ProfileAdjustment, VideoCameraRole};

/// Потолок частоты кадров режима `Dual-Cam` при любом разрешении (`720p`/`1080p`/`4K`).
///
/// Решение владельца (09.12.2026): `Dual-Cam` пишет ТОЛЬКО `24` или `30 fps`, обе камеры на одной частоте,
/// кадры идут парами. Выбор `50/60/120` честно откатывается до `30` с индикацией на верхней плашке —
/// так же, как у фронтальной камеры. Это правило режима, а не паспорт устройства, поэтому оно не поле
/// [`VideoDeviceLimits`].
pub const DUAL_CAM_MAX_FPS: VideoFps = VideoFps::Fps30;

/// Частота, до которой откатывается запрос `120 fps` на задней камере без аппаратного 120 fps RAW.
const REAR_FALLBACK_FROM_120_FPS: VideoFps = VideoFps::Fps60;

/// Какой стороной снимает одиночная камера (для выбора [`VideoCameraRole`] без зависимости от `camera-contract`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCaptureFacing {
    /// Задняя (или внешняя) камера — пишет основная задняя.
    Rear,
    /// Фронтальная камера.
    Front,
}

impl VideoCameraRole {
    /// Роль камеры для видеозаписи: включённый `Dual-Cam` важнее стороны, иначе фронталка или основная задняя.
    ///
    /// Единственное место этого сопоставления — его используют экран и драйвер приложения.
    pub const fn for_video_capture(dual_cam: DualCamToggle, facing: VideoCaptureFacing) -> Self {
        if dual_cam.is_enabled() {
            return Self::DualCamRearPlusFront;
        }
        match facing {
            VideoCaptureFacing::Front => Self::Front,
            VideoCaptureFacing::Rear => Self::MainRear,
        }
    }
}

/// Итог применения потолка камеры к запрошенной частоте кадров.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CameraFpsClamp {
    /// Камера отдаёт ровно запрошенную частоту.
    Unchanged(VideoFps),
    /// Запрошенная частота выше потолка камеры/режима — честно снижена.
    LimitedByCamera {
        /// Что просил пользователь.
        requested: VideoFps,
        /// Что фактически отдаёт камера.
        effective: VideoFps,
    },
}

impl CameraFpsClamp {
    /// Частота, с которой реально пойдёт запись.
    pub const fn effective(self) -> VideoFps {
        match self {
            Self::Unchanged(fps) => fps,
            Self::LimitedByCamera { effective, .. } => effective,
        }
    }

    /// Исходный выбор пользователя, если он был снижен (для индикации отката на плашке).
    pub const fn limited_from(self) -> Option<VideoFps> {
        match self {
            Self::Unchanged(_) => None,
            Self::LimitedByCamera { requested, .. } => Some(requested),
        }
    }

    /// Честная корректировка профиля для резолвера, если частота была снижена.
    pub const fn adjustment(self) -> Option<ProfileAdjustment> {
        match self {
            Self::Unchanged(_) => None,
            Self::LimitedByCamera { requested, effective } => {
                Some(ProfileAdjustment::FpsLimitedByCamera { requested, effective })
            }
        }
    }

    /// Снижает `requested` до `ceiling`, если он выше; иначе оставляет как есть.
    fn cap(requested: VideoFps, ceiling: VideoFps) -> Self {
        if requested > ceiling {
            Self::LimitedByCamera {
                requested,
                effective: ceiling,
            }
        } else {
            Self::Unchanged(requested)
        }
    }
}

/// Применяет потолок частоты кадров выбранной камеры/режима к запросу пользователя.
///
/// Правила: фронталка — до [`VideoDeviceLimits::front_max_fps`]; `Dual-Cam` — до [`DUAL_CAM_MAX_FPS`]
/// при любом разрешении; задние камеры без аппаратного 120 fps RAW откатывают `120` до `60`.
pub fn clamp_camera_fps(camera: VideoCameraRole, requested: VideoFps, limits: &VideoDeviceLimits) -> CameraFpsClamp {
    match camera {
        VideoCameraRole::Front => CameraFpsClamp::cap(requested, limits.front_max_fps),
        VideoCameraRole::DualCamRearPlusFront => CameraFpsClamp::cap(requested, DUAL_CAM_MAX_FPS),
        VideoCameraRole::MainRear => clamp_rear_120(requested, limits.main_supports_120fps_raw),
        VideoCameraRole::UltraWideRear => clamp_rear_120(requested, limits.ultrawide_supports_120fps_raw),
    }
}

/// Задняя камера: ограничение есть только у `120 fps`, когда у сенсора нет аппаратного 120 fps RAW.
fn clamp_rear_120(requested: VideoFps, supports_120fps_raw: bool) -> CameraFpsClamp {
    if requested == VideoFps::Fps120 && !supports_120fps_raw {
        CameraFpsClamp::LimitedByCamera {
            requested,
            effective: REAR_FALLBACK_FROM_120_FPS,
        }
    } else {
        CameraFpsClamp::Unchanged(requested)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_FPS: [VideoFps; 5] = [
        VideoFps::Fps24,
        VideoFps::Fps30,
        VideoFps::Fps50,
        VideoFps::Fps60,
        VideoFps::Fps120,
    ];

    #[test]
    fn dual_cam_caps_every_fps_above_30_and_keeps_24_and_30() {
        let limits = VideoDeviceLimits::oneplus_cph2447();
        for requested in ALL_FPS {
            let clamp = clamp_camera_fps(VideoCameraRole::DualCamRearPlusFront, requested, &limits);
            if requested > VideoFps::Fps30 {
                assert_eq!(
                    clamp,
                    CameraFpsClamp::LimitedByCamera {
                        requested,
                        effective: VideoFps::Fps30
                    }
                );
                assert_eq!(clamp.effective(), VideoFps::Fps30);
                assert_eq!(clamp.limited_from(), Some(requested));
                assert_eq!(
                    clamp.adjustment(),
                    Some(ProfileAdjustment::FpsLimitedByCamera {
                        requested,
                        effective: VideoFps::Fps30
                    })
                );
            } else {
                assert_eq!(clamp, CameraFpsClamp::Unchanged(requested));
                assert_eq!(clamp.effective(), requested);
                assert_eq!(clamp.limited_from(), None);
                assert_eq!(clamp.adjustment(), None);
            }
        }
    }

    #[test]
    fn front_follows_device_ceiling_from_limits() {
        let mut limits = VideoDeviceLimits::oneplus_cph2447();
        assert_eq!(
            clamp_camera_fps(VideoCameraRole::Front, VideoFps::Fps60, &limits).effective(),
            VideoFps::Fps30
        );
        assert_eq!(
            clamp_camera_fps(VideoCameraRole::Front, VideoFps::Fps24, &limits),
            CameraFpsClamp::Unchanged(VideoFps::Fps24)
        );
        // Потолок фронталки берётся из паспорта устройства, а не зашит в правило.
        limits.front_max_fps = VideoFps::Fps60;
        assert_eq!(
            clamp_camera_fps(VideoCameraRole::Front, VideoFps::Fps60, &limits),
            CameraFpsClamp::Unchanged(VideoFps::Fps60)
        );
        // Потолок Dual-Cam — правило режима, паспорт фронталки его не поднимает.
        assert_eq!(
            clamp_camera_fps(VideoCameraRole::DualCamRearPlusFront, VideoFps::Fps60, &limits).effective(),
            VideoFps::Fps30
        );
    }

    #[test]
    fn rear_cameras_only_limit_120_without_hardware_raw() {
        let limits = VideoDeviceLimits::oneplus_cph2447();
        assert_eq!(
            clamp_camera_fps(VideoCameraRole::MainRear, VideoFps::Fps120, &limits),
            CameraFpsClamp::Unchanged(VideoFps::Fps120)
        );
        assert_eq!(
            clamp_camera_fps(VideoCameraRole::UltraWideRear, VideoFps::Fps120, &limits),
            CameraFpsClamp::LimitedByCamera {
                requested: VideoFps::Fps120,
                effective: VideoFps::Fps60
            }
        );
        for requested in VideoFps::STANDARD_ALL {
            assert_eq!(
                clamp_camera_fps(VideoCameraRole::UltraWideRear, requested, &limits),
                CameraFpsClamp::Unchanged(requested)
            );
        }
    }

    #[test]
    fn role_for_video_capture_prefers_dual_cam_over_facing() {
        assert_eq!(
            VideoCameraRole::for_video_capture(DualCamToggle::On, VideoCaptureFacing::Front),
            VideoCameraRole::DualCamRearPlusFront
        );
        assert_eq!(
            VideoCameraRole::for_video_capture(DualCamToggle::On, VideoCaptureFacing::Rear),
            VideoCameraRole::DualCamRearPlusFront
        );
        assert_eq!(
            VideoCameraRole::for_video_capture(DualCamToggle::Off, VideoCaptureFacing::Front),
            VideoCameraRole::Front
        );
        assert_eq!(
            VideoCameraRole::for_video_capture(DualCamToggle::Off, VideoCaptureFacing::Rear),
            VideoCameraRole::MainRear
        );
    }
}
