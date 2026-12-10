//! Чистый план взвода: видеорежим камеры против QuickTake «ровно превью фото», фронт без OIS.

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::ids::LensFacing;
use camera_contract::stream::{ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::ThreeAProfile;
use render_loop::viewfinder::{DualCamArm, DualCamRenderConfig, StabilizationRequest, VideoProbeChainMode};
use video_contract::{
    PhotoFrameShape, StabilizationMode, StabilizationSettings, VideoDeviceLimits, VideoFps, VideoProfileRequest,
    VideoResolution, VideoSourceFrame, resolve_video_profile,
};
use video_stabilization::{
    FramingPolicy, OisCompensationMode, StabilizationLatencyBudgets, StabilizationLatencyBudgetsSpec,
    VideoOrientationHint,
};

use super::*;

fn request(stabilization: StabilizationMode, setup: CameraSetup, facing: LensFacing) -> VideoArmRequest {
    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            stabilization,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    VideoArmRequest {
        profile,
        stabilization: StabilizationSettings::default(),
        orientation: VideoOrientationHint::from_degrees_cw(90),
        facing,
        dual_cam: DualCamRequest::Off,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        source_frame: VideoSourceFrame::MatchesFile,
        setup,
        lifetime: ArmLifetime::UntilDisarm,
    }
}

/// План взвода при бюджетах задержки стабилизатора по умолчанию (`67 / 133 мс`).
fn plan_arm_with_default_budgets(request: &VideoArmRequest, rear_ois_mode: OisCompensationMode) -> ArmPlan {
    plan_arm(request, rear_ois_mode, StabilizationLatencyBudgets::DEFAULT)
}

#[test]
fn video_mode_with_stabilization_wants_four_by_three_file_rate_ois_video_three_a_and_look_ahead() {
    let plan = plan_arm_with_default_budgets(
        &request(StabilizationMode::Standard, CameraSetup::VideoMode, LensFacing::Back),
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.camera.readout, Some(ReadoutAspect::FourByThree));
    assert_eq!(plan.camera.frame_rate, TargetFrameRate::new(60).ok());
    assert_eq!(plan.camera.optical_stabilization, OpticalStabilizationControl::On);
    assert_eq!(plan.camera.three_a, Some(ThreeAProfile::Video));
    // Глубина — бюджет задержки режима при частоте файла: одно число и камере (пул), и стабилизатору рендера.
    let depth = video_stabilization::look_ahead_frames(
        StabilizationMode::Standard,
        VideoFps::Fps60,
        StabilizationLatencyBudgets::DEFAULT,
    ) as u32;
    assert!(depth > 0);
    // ОДНА величина: потребность пула (то, что уйдёт потоку кадров) равна глубине очереди стабилизатора в спецификации.
    assert_eq!(plan.spec.pool_demand().look_ahead_frames, depth);
    assert!(
        matches!(plan.spec.stabilization, StabilizationRequest::Active(config) if config.look_ahead_frames == depth as usize)
    );
    assert!(
        plan.spec.pool_demand().in_flight_frames > 0,
        "шаги в полёте нужны взведённому пути при любой стабилизации"
    );
    assert_eq!(plan.spec.target_extent.width, 3840);
}

#[test]
fn video_mode_without_stabilization_keeps_baseline_readout_and_vendor_ois() {
    let plan = plan_arm_with_default_budgets(
        &request(StabilizationMode::Off, CameraSetup::VideoMode, LensFacing::Back),
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.camera.readout, None, "без стабилизации кадрирование — базовое");
    assert_eq!(
        plan.camera.optical_stabilization,
        OpticalStabilizationControl::VendorDefault
    );
    assert_eq!(plan.spec.pool_demand().look_ahead_frames, 0);
    assert_eq!(plan.spec.stabilization, StabilizationRequest::Off);
}

#[test]
fn front_camera_stabilizes_by_gyro_only() {
    let plan = plan_arm_with_default_budgets(
        &request(StabilizationMode::Standard, CameraSetup::VideoMode, LensFacing::Front),
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.camera.optical_stabilization, OpticalStabilizationControl::Off);
    assert!(
        matches!(plan.spec.stabilization, StabilizationRequest::Active(config) if config.ois_mode == OisCompensationMode::PureGyro)
    );
}

#[test]
fn quicktake_keeps_the_photo_stream_untouched_turns_stabilization_off_and_switches_three_a_to_video() {
    let plan = plan_arm_with_default_budgets(
        &request(
            StabilizationMode::Horizon,
            CameraSetup::KeepCurrentStream,
            LensFacing::Back,
        ),
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.camera.readout, None);
    assert_eq!(plan.camera.frame_rate, None);
    assert_eq!(
        plan.camera.three_a,
        Some(ThreeAProfile::Video),
        "экспозиция QuickTake — видео-профиль, кадрирование прежнее"
    );
    assert_eq!(plan.spec.pool_demand().look_ahead_frames, 0);
    assert_eq!(
        plan.camera.optical_stabilization,
        OpticalStabilizationControl::VendorDefault
    );
    assert_eq!(plan.spec.stabilization, StabilizationRequest::Off);
    assert_eq!(plan.spec.stab_margin_cells.width, 0);
}

/// Поле обработки выводит поток рендера из режима стабилизации, а план взвода никакого запаса поверх него не просит ни в
/// одном режиме (раньше все режимы со стабилизацией несли фиксированный запас `64×456` ячеек — весь сенсор).
#[test]
fn no_stabilization_mode_asks_the_render_for_an_extra_processing_margin() {
    for mode in [
        StabilizationMode::Off,
        StabilizationMode::Standard,
        StabilizationMode::Action,
        StabilizationMode::Horizon,
    ] {
        let plan = plan_arm_with_default_budgets(
            &request(mode, CameraSetup::VideoMode, LensFacing::Back),
            OisCompensationMode::PureGyro,
        );
        assert_eq!(plan.spec.stab_margin_cells, StabilizationMarginCells::NONE, "{mode:?}");
    }
}

#[test]
fn dual_cam_request_reaches_both_the_spec_and_the_camera_targets() {
    let config = DualCamRenderConfig {
        enabled: true,
        ..DualCamRenderConfig::default()
    };
    let plan = plan_arm_with_default_budgets(
        &VideoArmRequest {
            dual_cam: DualCamRequest::RearPlusFront(config),
            ..request(StabilizationMode::Off, CameraSetup::VideoMode, LensFacing::Back)
        },
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.spec.dual_cam, DualCamArm::RearPlusFront(config));
    assert_eq!(
        plan.camera.dual_cam,
        DualCamCamera::RearPlusFront { fps: plan.spec.fps }
    );
}

#[test]
fn stream_rate_maps_only_to_existing_file_rates() {
    assert_eq!(
        video_fps_of_stream(TargetFrameRate::new(30).unwrap()),
        Some(VideoFps::Fps30)
    );
    assert_eq!(video_fps_of_stream(TargetFrameRate::new(25).unwrap()), None);
}

#[test]
fn quicktake_from_a_four_by_three_photo_asks_the_render_for_the_photo_frame_but_keeps_the_sixteen_by_nine_file() {
    let photo_frame = VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree);
    let plan = plan_arm_with_default_budgets(
        &VideoArmRequest {
            source_frame: photo_frame,
            ..request(StabilizationMode::Off, CameraSetup::KeepCurrentStream, LensFacing::Back)
        },
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.spec.source_frame, photo_frame, "кадр цепочки — кадр превью фото");
    assert_eq!(
        (plan.spec.target_extent.width, plan.spec.target_extent.height),
        (3840, 2160),
        "кадр файла остаётся 16:9: окно берёт render, формат кодера не меняется"
    );
    assert_eq!(plan.spec.encoder_format().extent, plan.spec.target_extent);
}

#[test]
fn video_mode_plan_never_carries_a_photo_window() {
    let plan = plan_arm_with_default_budgets(
        &request(StabilizationMode::Standard, CameraSetup::VideoMode, LensFacing::Back),
        OisCompensationMode::HybridWithOis,
    );
    assert_eq!(plan.spec.source_frame, VideoSourceFrame::MatchesFile);
}

#[test]
fn launch_latency_budgets_reach_the_pool_depth_and_the_render_stabilizer_together() {
    // Параметры запуска `stab_budget_*`: Standard 133 мс вместо 67 — при 60 к/с это 8 кадров вместо 4.
    let budgets = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
        standard: std::time::Duration::from_millis(133),
        action_and_horizon: std::time::Duration::from_millis(200),
    })
    .expect("бюджеты в пределах");
    let plan = plan_arm(
        &request(StabilizationMode::Standard, CameraSetup::VideoMode, LensFacing::Back),
        OisCompensationMode::HybridWithOis,
        budgets,
    );
    assert_eq!(plan.spec.pool_demand().look_ahead_frames, 8, "пул кадров");
    let StabilizationRequest::Active(config) = plan.spec.stabilization else {
        panic!("стабилизация обязана быть активной");
    };
    assert_eq!(config.look_ahead_frames, 8, "очередь стабилизатора");
    // Сам фильтр получает те же бюджеты: иначе изменилась бы только глубина пула.
    assert_eq!(config.latency_budgets, budgets);

    // QuickTake (ровно текущий поток) стабилизации не имеет, и бюджеты его не касаются.
    let quick_take = plan_arm(
        &request(
            StabilizationMode::Standard,
            CameraSetup::KeepCurrentStream,
            LensFacing::Back,
        ),
        OisCompensationMode::HybridWithOis,
        budgets,
    );
    assert_eq!(quick_take.spec.pool_demand().look_ahead_frames, 0);
    assert_eq!(quick_take.spec.stabilization, StabilizationRequest::Off);
}

/// Запрос с заданными разрешением и частотой (остальное — как в [`request`]).
fn request_in_format(resolution: VideoResolution, fps: VideoFps, setup: CameraSetup) -> VideoArmRequest {
    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution,
            fps,
            stabilization: StabilizationMode::Off,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    VideoArmRequest {
        profile,
        ..request(StabilizationMode::Off, setup, LensFacing::Back)
    }
}

/// Решение владельца 10.12.2026: «точка в точку» — только `4K` на `50/60 к/с`; `24/30`, `1080p`, `720p` и QuickTake
/// остаются на полном угле обзора. Приложение лишь выбирает политику по формату, формулу окна ведёт стабилизация.
#[test]
fn pixel_exact_framing_is_chosen_only_for_four_k_at_fifty_or_sixty() {
    let rows = [
        (
            VideoResolution::Uhd4K,
            VideoFps::Fps60,
            CameraSetup::VideoMode,
            FramingPolicy::SensorPixelExact,
        ),
        (
            VideoResolution::Uhd4K,
            VideoFps::Fps50,
            CameraSetup::VideoMode,
            FramingPolicy::SensorPixelExact,
        ),
        (
            VideoResolution::Uhd4K,
            VideoFps::Fps30,
            CameraSetup::VideoMode,
            FramingPolicy::FullFieldOfView,
        ),
        (
            VideoResolution::Uhd4K,
            VideoFps::Fps24,
            CameraSetup::VideoMode,
            FramingPolicy::FullFieldOfView,
        ),
        (
            VideoResolution::P1080,
            VideoFps::Fps60,
            CameraSetup::VideoMode,
            FramingPolicy::FullFieldOfView,
        ),
        (
            VideoResolution::P720,
            VideoFps::Fps60,
            CameraSetup::VideoMode,
            FramingPolicy::FullFieldOfView,
        ),
        (
            VideoResolution::Uhd4K,
            VideoFps::Fps60,
            CameraSetup::KeepCurrentStream,
            FramingPolicy::FullFieldOfView,
        ),
    ];
    for (resolution, fps, setup, expected) in rows {
        let plan = plan_arm_with_default_budgets(
            &request_in_format(resolution, fps, setup),
            OisCompensationMode::HybridWithOis,
        );
        assert_eq!(plan.spec.framing, expected, "{resolution:?} {fps:?} {setup:?}");
    }
}

/// Смена `4K30 ↔ 4K60` — разные спецификации взвода (другая кадрировка и частота): цепочка перестраивается, а не
/// «подправляется» на месте; поле обработки спецификации следует кадрировке (`3856×2176` против `4096×2368`).
#[test]
fn switching_between_four_k_thirty_and_sixty_changes_the_spec_and_the_processed_field() {
    let sixty = plan_arm_with_default_budgets(
        &request_in_format(VideoResolution::Uhd4K, VideoFps::Fps60, CameraSetup::VideoMode),
        OisCompensationMode::HybridWithOis,
    );
    let thirty = plan_arm_with_default_budgets(
        &request_in_format(VideoResolution::Uhd4K, VideoFps::Fps30, CameraSetup::VideoMode),
        OisCompensationMode::HybridWithOis,
    );
    assert_ne!(sixty.spec, thirty.spec);
    let field = |plan: &ArmPlan| {
        video_stabilization::ProcessingFieldRequest {
            framing: plan.spec.framing,
            ..video_stabilization::ProcessingFieldRequest::UNSTABILIZED
        }
        .resolve(
            camera_contract::geometry::PixelSize::new(4096, 3072),
            camera_contract::geometry::PixelSize::new(3840, 2160),
        )
        .expect("поле")
        .size()
    };
    assert_eq!(field(&sixty), camera_contract::geometry::PixelSize::new(3856, 2176));
    assert_eq!(field(&thirty), camera_contract::geometry::PixelSize::new(4096, 2368));
}
