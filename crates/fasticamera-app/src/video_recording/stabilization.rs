//! План настройки живой GPU-стабилизации для `ProductVideoRecorder` (сессия 07).
//!
//! Связывает продуктовый [`ResolvedVideoProfile`] с конкретными требованиями
//! нижней инфраструктуры:
//! * глубина `look-ahead` пула в `RawFrameStream` — по бюджету задержки режима и частоте кадров
//!   (по умолчанию `Standard ≈ 67 мс`, `Action`/`Horizon ≈ 133 мс`; `0` при `Off`), см.
//!   [`stabilization_look_ahead_frames`]. Бюджеты приходят из конфигурации запуска
//!   ([`crate::video_stabilization_config`]): владелец подбирает их на телефоне сравнением A/B без пересборки;
//! * формат считывания сенсора `4:3` (`ReadoutAspect::FourByThree`) для максимального вертикального запаса;
//! * явный режим OIS через Camera2 (`On` для `HybridWithOis`, `Off` для `PureGyro`, `VendorDefault` при выключенной стабилизации);
//! * конфигурация `VideoStabilizationAttachConfig` для `render-loop` (`FixedScale` в 4K Horizon для `±30°+`).

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::stream::ReadoutAspect;
use render_loop::viewfinder::VideoStabilizationAttachConfig;
use video_contract::{HorizonBehavior, ResolvedVideoProfile, StabilizationMode, StabilizationSettings, VideoFps};
use video_stabilization::{
    HorizonLevelingCropPolicy, OisCompensationMode, StabilizationLatencyBudgets, VideoOrientationHint,
};

/// Запас кадров `look-ahead` пула под самый глубокий режим стабилизации при частоте `fps` и бюджетах запуска.
///
/// Нужен стендовым сценариям, которые заказывают пул `RawFrameStream` напрямую, до взвода и не зная режима.
/// Это глубина под выбранные бюджеты, а НЕ потолок [`video_stabilization::MAX_LOOK_AHEAD_FRAMES`]: каждый
/// кадр пула — буфер RAW (`≈ 15 МиБ`), лишние кадры едят память и греют телефон. Боевой путь записи берёт
/// точную глубину под режим из [`stabilization_look_ahead_frames`].
#[must_use]
pub fn stabilization_pool_reserve_frames(fps: VideoFps, budgets: StabilizationLatencyBudgets) -> u32 {
    let deepest = [
        StabilizationMode::Standard,
        StabilizationMode::Action,
        StabilizationMode::Horizon,
    ]
    .into_iter()
    .map(|mode| video_stabilization::look_ahead_frames(mode, fps, budgets))
    .max()
    .unwrap_or(0);
    // Глубина ограничена `MAX_LOOK_AHEAD_FRAMES` (12), в `u32` помещается всегда.
    u32::try_from(deepest).unwrap_or(u32::MAX)
}

/// Глубина `look-ahead` в кадрах для профиля записи: бюджет задержки режима, переведённый в кадры при
/// частоте съёмки профиля (бюджеты по умолчанию, `60 к/с`: `Standard` — `4`, `Action`/`Horizon` — `8`;
/// `30 к/с`: `2` и `4`).
///
/// Одно и то же число обязано уйти и в пул `RawFrameStream`, и в стабилизатор потока рендера: пул короче
/// очереди стабилизатора душит поток кадров, пул длиннее — зря держит память.
#[must_use]
pub fn stabilization_look_ahead_frames(profile: &ResolvedVideoProfile, budgets: StabilizationLatencyBudgets) -> usize {
    video_stabilization::look_ahead_frames(profile.stabilization, profile.capture_fps, budgets)
}

/// Полный запас ячеек 2×2 для 4K (весь сенсор 4096×3072 = 2048×1536 ячеек под наклон `±30°+`);
/// в `1080p` `resolve_video_warp` дополнительно зажимает шаг до `min(64)` для изотропного `AreaBox`.
pub const ACTIVE_STABILIZATION_MARGIN_CELLS: (u32, u32) = (64, 456);

/// Согласованный план включения/отключения стабилизации для одного старта записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoStabilizationPlan {
    /// Сколько кадров запаса потребовать от пула `RawFrameStream` (`0` при `Off`, иначе глубина режима).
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
    /// Строит согласованный план стабилизации с заданными чувствительностью и кривой панорамирования.
    ///
    /// `latency_budgets` — бюджеты задержки из конфигурации запуска: по ним считается глубина `look-ahead`
    /// и для пула кадров, и для стабилизатора.
    #[must_use]
    pub fn from_profile_and_settings(
        profile: &ResolvedVideoProfile,
        settings: StabilizationSettings,
        ois_mode: OisCompensationMode,
        orientation_hint: VideoOrientationHint,
        latency_budgets: StabilizationLatencyBudgets,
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

        let look_ahead_frames = stabilization_look_ahead_frames(profile, latency_budgets);
        let attach = VideoStabilizationAttachConfig {
            mode: profile.stabilization,
            look_ahead_frames,
            latency_budgets,
            horizon_behavior: profile.horizon_behavior,
            ois_mode,
            // Для 4K Horizon Leveling используем полный 4:3 сенсор с базовым кропом `1.32×` (±30°+).
            horizon_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            orientation_hint,
            sensitivity: settings.sensitivity,
            pan_response: settings.pan_response,
        };

        Self {
            // Глубина ограничена `MAX_LOOK_AHEAD_FRAMES` (12), в `u32` помещается всегда.
            look_ahead_frames: u32::try_from(look_ahead_frames).unwrap_or(u32::MAX),
            stab_margin_cells: ACTIVE_STABILIZATION_MARGIN_CELLS,
            preferred_readout: Some(ReadoutAspect::FourByThree),
            optical_stabilization,
            attach: Some(attach),
        }
    }

    /// Строит согласованный план стабилизации из видеопрофиля, стратегии OIS и ориентации ролика.
    #[must_use]
    pub fn from_profile(
        profile: &ResolvedVideoProfile,
        ois_mode: OisCompensationMode,
        orientation_hint: VideoOrientationHint,
        latency_budgets: StabilizationLatencyBudgets,
    ) -> Self {
        Self::from_profile_and_settings(
            profile,
            StabilizationSettings {
                mode: profile.stabilization,
                ..StabilizationSettings::default()
            },
            ois_mode,
            orientation_hint,
            latency_budgets,
        )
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
    use std::time::Duration;

    use raw_frame_stream::RawFrameStreamConfig;
    use video_contract::{
        VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoProfileRequest, VideoResolution, resolve_video_profile,
    };
    use video_stabilization::StabilizationLatencyBudgetsSpec;

    use super::*;

    fn resolve_with(resolution: VideoResolution, stabilization: StabilizationMode) -> ResolvedVideoProfile {
        resolve_at(resolution, VideoFps::Fps60, stabilization)
    }

    /// План при бюджетах задержки по умолчанию (`67 / 133 мс`).
    fn plan_with_default_budgets(
        profile: &ResolvedVideoProfile,
        ois_mode: OisCompensationMode,
        orientation_hint: VideoOrientationHint,
    ) -> VideoStabilizationPlan {
        VideoStabilizationPlan::from_profile(
            profile,
            ois_mode,
            orientation_hint,
            StabilizationLatencyBudgets::DEFAULT,
        )
    }

    fn resolve_at(
        resolution: VideoResolution,
        fps: VideoFps,
        stabilization: StabilizationMode,
    ) -> ResolvedVideoProfile {
        resolve_video_profile(
            &VideoProfileRequest {
                resolution,
                fps,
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
        let plan = plan_with_default_budgets(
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
    fn action_hybrid_with_ois_requests_4_3_look_ahead_8_and_ois_on() {
        let profile = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Action);
        let plan = plan_with_default_budgets(
            &profile,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::Portrait90,
        );

        assert!(plan.is_active());
        // Action при 60 к/с: бюджет 133 мс = 8 кадров.
        assert_eq!(plan.look_ahead_frames, 8);
        assert_eq!(plan.stab_margin_cells, ACTIVE_STABILIZATION_MARGIN_CELLS);
        assert_eq!(plan.preferred_readout, Some(ReadoutAspect::FourByThree));
        assert_eq!(plan.optical_stabilization, OpticalStabilizationControl::On);
        let attach = plan.attach.expect("attach config must be present");
        assert_eq!(attach.mode, StabilizationMode::Action);
        assert_eq!(attach.look_ahead_frames, 8);
        assert_eq!(attach.ois_mode, OisCompensationMode::HybridWithOis);
        assert_eq!(attach.horizon_crop_policy, HorizonLevelingCropPolicy::FixedScale);
        assert_eq!(attach.orientation_hint, VideoOrientationHint::Portrait90);
    }

    #[test]
    fn look_ahead_depth_follows_mode_budget_and_frame_rate_for_pool_and_stabilizer_alike() {
        // (режим, частота, ожидаемая глубина): Standard ≈ 67 мс, Action/Horizon ≈ 133 мс.
        let cases = [
            (StabilizationMode::Standard, VideoFps::Fps60, 4_usize),
            (StabilizationMode::Action, VideoFps::Fps60, 8),
            (StabilizationMode::Horizon, VideoFps::Fps60, 8),
            (StabilizationMode::Standard, VideoFps::Fps30, 2),
            (StabilizationMode::Action, VideoFps::Fps30, 4),
            (StabilizationMode::Standard, VideoFps::Fps24, 2),
            (StabilizationMode::Action, VideoFps::Fps24, 3),
        ];
        for (mode, fps, expected_frames) in cases {
            let profile = resolve_at(VideoResolution::Uhd4K, fps, mode);
            assert_eq!(
                profile.capture_fps, fps,
                "профиль обязан снимать с запрошенной частотой"
            );
            let plan = plan_with_default_budgets(
                &profile,
                OisCompensationMode::HybridWithOis,
                VideoOrientationHint::Landscape0,
            );
            let attach = plan.attach.expect("attach config must be present");
            assert_eq!(
                attach.look_ahead_frames, expected_frames,
                "{mode:?} @ {fps:?}: стабилизатор"
            );
            assert_eq!(
                plan.look_ahead_frames as usize, expected_frames,
                "{mode:?} @ {fps:?}: пул"
            );
            // Запас стендовых сценариев покрывает любой режим на этой частоте.
            let reserve = stabilization_pool_reserve_frames(fps, StabilizationLatencyBudgets::DEFAULT);
            assert!(
                attach.look_ahead_frames <= reserve as usize,
                "{mode:?} @ {fps:?}: запас {reserve}"
            );
        }
    }

    #[test]
    fn launch_budgets_set_the_depth_for_pool_and_stabilizer_and_the_pool_can_hold_it() {
        // Сравнение A/B на телефоне: Standard 100 мс, Action/Horizon 200 мс (потолок).
        let budgets = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            standard: Duration::from_millis(100),
            action_and_horizon: Duration::from_millis(200),
        })
        .expect("бюджеты в пределах");
        let cases = [
            (StabilizationMode::Standard, VideoFps::Fps60, 6_usize),
            (StabilizationMode::Action, VideoFps::Fps60, 12),
            (StabilizationMode::Horizon, VideoFps::Fps60, 12),
            (StabilizationMode::Standard, VideoFps::Fps30, 3),
            (StabilizationMode::Horizon, VideoFps::Fps30, 6),
        ];
        for (mode, fps, expected_frames) in cases {
            let profile = resolve_at(VideoResolution::Uhd4K, fps, mode);
            let plan = VideoStabilizationPlan::from_profile(
                &profile,
                OisCompensationMode::HybridWithOis,
                VideoOrientationHint::Landscape0,
                budgets,
            );
            let attach = plan.attach.expect("attach config must be present");
            assert_eq!(
                attach.look_ahead_frames, expected_frames,
                "{mode:?} @ {fps:?}: стабилизатор"
            );
            // Те же бюджеты обязаны дойти до фильтра: иначе меняется только глубина пула, а окно остаётся прежним.
            assert_eq!(attach.latency_budgets, budgets, "{mode:?} @ {fps:?}: бюджеты фильтра");
            assert_eq!(
                plan.look_ahead_frames as usize, expected_frames,
                "{mode:?} @ {fps:?}: пул"
            );
            // Пул обязан уметь удержать заказанную глубину — иначе взвод падает на телефоне.
            assert_eq!(
                RawFrameStreamConfig::check_video_look_ahead_frames(plan.look_ahead_frames),
                Ok(()),
                "{mode:?} @ {fps:?}: пул не принимает глубину {}",
                plan.look_ahead_frames
            );
        }
        // Выключенной стабилизации бюджеты не касаются.
        let off = VideoStabilizationPlan::from_profile(
            &resolve_with(VideoResolution::Uhd4K, StabilizationMode::Off),
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::Landscape0,
            budgets,
        );
        assert_eq!(off.look_ahead_frames, 0);
        assert_eq!(off.attach, None);
    }

    #[test]
    fn stabilizer_ceiling_fits_the_pool_ceiling_and_scenario_reserve_follows_the_budgets() {
        // Два потолка живут в разных crate-ах: стабилизатор не должен просить больше, чем умеет пул.
        let stabilizer_ceiling = u32::try_from(video_stabilization::MAX_LOOK_AHEAD_FRAMES).expect("потолок мал");
        assert_eq!(
            RawFrameStreamConfig::check_video_look_ahead_frames(stabilizer_ceiling),
            Ok(())
        );
        // Запас стендовых сценариев — глубина под выбранные бюджеты, а не потолок: лишние RAW-кадры греют телефон.
        let defaults = StabilizationLatencyBudgets::DEFAULT;
        assert_eq!(stabilization_pool_reserve_frames(VideoFps::Fps60, defaults), 8);
        assert_eq!(stabilization_pool_reserve_frames(VideoFps::Fps30, defaults), 4);
        // Самым глубоким может оказаться и `Standard`, если владелец так выбрал бюджеты.
        let standard_deeper = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            standard: Duration::from_millis(200),
            action_and_horizon: Duration::from_millis(100),
        })
        .expect("бюджеты в пределах");
        assert_eq!(stabilization_pool_reserve_frames(VideoFps::Fps60, standard_deeper), 12);
        assert_eq!(stabilization_pool_reserve_frames(VideoFps::Fps30, standard_deeper), 6);
    }

    #[test]
    fn pure_gyro_explicitly_turns_ois_off() {
        let profile = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Standard);
        let plan = plan_with_default_budgets(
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
        let plan_4k = plan_with_default_budgets(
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
        let plan_1080 = plan_with_default_budgets(
            &profile_1080,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::from_degrees_cw(90),
        );
        let attach_1080 = plan_1080.attach.expect("1080p horizon attach");
        assert_eq!(attach_1080.horizon_behavior, HorizonBehavior::Full360Lock);
        assert_eq!(attach_1080.orientation_hint, VideoOrientationHint::Portrait90);
        assert!(is_full_360_lock(attach_1080.horizon_behavior));
    }

    #[test]
    fn custom_sensitivity_and_pan_response_propagate_into_attach_config() {
        use video_contract::{PanResponseCurve, StabilizationSensitivity};

        let profile = resolve_with(VideoResolution::Uhd4K, StabilizationMode::Standard);
        let settings = StabilizationSettings {
            mode: StabilizationMode::Standard,
            sensitivity: StabilizationSensitivity::try_from(85).unwrap(),
            pan_response: PanResponseCurve::LockedHold,
        };
        let plan = VideoStabilizationPlan::from_profile_and_settings(
            &profile,
            settings,
            OisCompensationMode::HybridWithOis,
            VideoOrientationHint::Landscape0,
            StabilizationLatencyBudgets::DEFAULT,
        );
        let attach = plan.attach.expect("attach config");
        assert_eq!(attach.sensitivity.value(), 85);
        assert_eq!(attach.pan_response, PanResponseCurve::LockedHold);
    }
}
