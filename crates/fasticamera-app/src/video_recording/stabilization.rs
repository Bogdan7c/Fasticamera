//! План настройки живой GPU-стабилизации для `ProductVideoRecorder` (сессия 07).
//!
//! Связывает продуктовый [`ResolvedVideoProfile`] с конкретными требованиями
//! нижней инфраструктуры:
//! * глубина `look-ahead` пула в `RawFrameStream` (`3` кадра при активной стабилизации, `0` при `Off`);
//! * формат считывания сенсора `4:3` (`ReadoutAspect::FourByThree`) для максимального вертикального запаса;
//! * явный режим OIS через Camera2 (`On` для `HybridWithOis`, `Off` для `PureGyro`, `VendorDefault` при выключенной стабилизации);
//! * конфигурация `VideoStabilizationAttachConfig` для `render-loop` (`FixedScale` в 4K Horizon для `±30°+`).

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::stream::ReadoutAspect;
use render_loop::viewfinder::VideoStabilizationAttachConfig;
use video_contract::{HorizonBehavior, ResolvedVideoProfile, StabilizationMode};
use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode, VideoOrientationHint};

/// Число кадров `look-ahead` по умолчанию для малозадержечного сглаживания (≤ 55 мс @ 60 fps).
pub const DEFAULT_STABILIZATION_LOOK_AHEAD_FRAMES: usize = 3;

/// Полный запас ячеек 2×2 для 4K (весь сенсор 4096×3072 = 2048×1536 ячеек под наклон `±30°+`);
/// в `1080p` `resolve_video_warp` дополнительно зажимает шаг до `min(64)` для изотропного `AreaBox`.
pub const ACTIVE_STABILIZATION_MARGIN_CELLS: (u32, u32) = (64, 456);

/// Согласованный план включения/отключения стабилизации для одного старта записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoStabilizationPlan {
    /// Сколько кадров запаса потребовать от пула `RawFrameStream` (`0` или `5`).
    pub look_ahead_frames: u32,
    /// Запас ячеек стабилизации для `VideoChain` (`(0, 0)` при `Off`, полный `4:3` запас при работе).
    pub stab_margin_cells: (u32, u32),
    /// Желаемое соотношение сторон считывания сенсора (`Some(FourByThree)` при активной стабилизации).
    pub preferred_readout: Option<ReadoutAspect>,
    /// Команда оптической стабилизации объектива (`VendorDefault`, `On` или `Off`).
    pub optical_stabilization: OpticalStabilizationControl,
    /// Конфигурация стабилизатора в потоке рендера (`None` при `StabilizationMode::Off`).
    pub attach: Option<VideoStabilizationAttachConfig>,
}

impl VideoStabilizationPlan {
    /// Строит согласованный план стабилизации из видеопрофиля, стратегии OIS и ориентации ролика.
    #[must_use]
    pub fn from_profile(
        profile: &ResolvedVideoProfile,
        ois_mode: OisCompensationMode,
        orientation_hint: VideoOrientationHint,
    ) -> Self {
        if profile.stabilization == StabilizationMode::Off {
            return Self {
                look_ahead_frames: 0,
                stab_margin_cells: (0, 0),
                preferred_readout: None,
                optical_stabilization: OpticalStabilizationControl::VendorDefault,
                attach: None,
            };
        }

        let optical_stabilization = match ois_mode {
            OisCompensationMode::HybridWithOis => OpticalStabilizationControl::On,
            OisCompensationMode::PureGyro => OpticalStabilizationControl::Off,
        };

        let attach = VideoStabilizationAttachConfig {
            mode: profile.stabilization,
            look_ahead_frames: DEFAULT_STABILIZATION_LOOK_AHEAD_FRAMES,
            horizon_behavior: profile.horizon_behavior,
            ois_mode,
            // Для 4K Horizon Leveling используем полный 4:3 сенсор с базовым кропом `1.32×` (±30°+).
            horizon_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            orientation_hint,
        };

        Self {
            look_ahead_frames: DEFAULT_STABILIZATION_LOOK_AHEAD_FRAMES as u32,
            stab_margin_cells: ACTIVE_STABILIZATION_MARGIN_CELLS,
            preferred_readout: Some(ReadoutAspect::FourByThree),
            optical_stabilization,
            attach: Some(attach),
        }
    }

    /// Удобный хелпер: активна ли стабилизация в этом запуске записи.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.attach.is_some()
    }
}

/// Удобный конструктор стратегии `HorizonBehavior` для сценариев: соответствует профилю, но
/// оставляет явный доступ к проверке.
#[must_use]
pub const fn is_full_360_lock(behavior: HorizonBehavior) -> bool {
    matches!(behavior, HorizonBehavior::Full360Lock)
}

#[cfg(test)]
mod tests {
    use video_contract::{
        VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution,
        resolve_video_profile,
    };

    use super::*;

    fn resolve_with(resolution: VideoResolution, stabilization: StabilizationMode) -> ResolvedVideoProfile {
        resolve_video_profile(
            &VideoProfileRequest {
                resolution,
                fps: VideoFps::Fps60,
                codec: VideoCodec::Hevc,
                color: VideoColorProfile::Sdr8Rec709,
                stabilization,
                ..VideoProfileRequest::default()
            },
            &VideoDeviceLimits::oneplus_cph2447(),
        )
    }

    #[test]
    fn off_mode_requests_zero_look_ahead_and_leaves_ois_and_readout_untouched() {
        let profile = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Off);
        let plan = VideoStabilizationPlan::from_profile(
            &profile,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::Landscape0,
        );

        assert!(!plan.is_active());
        assert_eq!(plan.look_ahead_frames, 0);
        assert_eq!(plan.stab_margin_cells, (0, 0));
        assert_eq!(plan.preferred_readout, None);
        assert_eq!(plan.optical_stabilization, OpticalStabilizationControl::VendorDefault);
        assert_eq!(plan.attach, None);
    }

    #[test]
    fn action_hybrid_with_ois_requests_4_3_look_ahead_3_and_ois_on() {
        let profile = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Action);
        let plan = VideoStabilizationPlan::from_profile(
            &profile,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::Portrait90,
        );

        assert!(plan.is_active());
        assert_eq!(plan.look_ahead_frames, 3);
        assert_eq!(plan.stab_margin_cells, ACTIVE_STABILIZATION_MARGIN_CELLS);
        assert_eq!(plan.preferred_readout, Some(ReadoutAspect::FourByThree));
        assert_eq!(plan.optical_stabilization, OpticalStabilizationControl::On);
        let attach = plan.attach.expect("attach config must be present");
        assert_eq!(attach.mode, StabilizationMode::Action);
        assert_eq!(attach.look_ahead_frames, 3);
        assert_eq!(attach.ois_mode, OisCompensationMode::HybridWithOis);
        assert_eq!(attach.horizon_crop_policy, HorizonLevelingCropPolicy::FixedScale);
        assert_eq!(attach.orientation_hint, VideoOrientationHint::Portrait90);
    }

    #[test]
    fn pure_gyro_explicitly_turns_ois_off() {
        let profile = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Standard);
        let plan = VideoStabilizationPlan::from_profile(
            &profile,
            OisCompensationMode::PureGyro,
            VideoOrientationHint::Landscape0,
        );

        assert_eq!(plan.optical_stabilization, OpticalStabilizationControl::Off);
        let attach = plan.attach.expect("attach config must be present");
        assert_eq!(attach.ois_mode, OisCompensationMode::PureGyro);
    }

    #[test]
    fn horizon_selects_fixed_scale_leveling_at_4k_and_360_lock_at_1080p() {
        let profile_4k = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Horizon);
        let plan_4k = VideoStabilizationPlan::from_profile(
            &profile_4k,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::from_degrees_cw(90),
        );
        let attach_4k = plan_4k.attach.expect("4K horizon attach");
        assert_eq!(attach_4k.horizon_behavior, HorizonBehavior::Leveling);
        assert_eq!(attach_4k.horizon_crop_policy, HorizonLevelingCropPolicy::FixedScale);
        assert_eq!(attach_4k.orientation_hint, VideoOrientationHint::Portrait90);
        assert!(!is_full_360_lock(attach_4k.horizon_behavior));

        let profile_1080 = resolve_with(VideoResolution::P1080, StabilizationMode::Horizon);
        let plan_1080 = VideoStabilizationPlan::from_profile(
            &profile_1080,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::from_degrees_cw(90),
        );
        let attach_1080 = plan_1080.attach.expect("1080p horizon attach");
        assert_eq!(attach_1080.horizon_behavior, HorizonBehavior::Full360Lock);
        assert_eq!(attach_1080.orientation_hint, VideoOrientationHint::Portrait90);
        assert!(is_full_360_lock(attach_1080.horizon_behavior));
    }
}
