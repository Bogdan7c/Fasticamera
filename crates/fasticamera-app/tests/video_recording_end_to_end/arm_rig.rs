//! Стенд взвода превью без службы и экрана (пакет C): настоящий `ProductVideoRecorder` + настоящий движок камеры
//! над фейковым бэкендом + фейковый рендер + пул кадров, который ЗАЩЁЛКИВАЕТ потребность в момент начала потока.
//!
//! Настоящий `RawFrameStream` фиксирует пул на `begin_stream`, то есть при перенастройке камеры. Пул-фейк
//! [`LatchingPool`] повторяет именно это: он не хранит «последнее значение», а запоминает, сколько раз камеру уже
//! перенастраивали в момент каждой установки потребности. Поэтому тест видит, какую потребность застал КАЖДЫЙ
//! начатый поток, и ловит неверный порядок «сначала перенастроили камеру, потом поставили пул».

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camera_android::BackendDiagnostics;
use camera_contract::fixtures::oneplus11_visible_cameras;
use camera_contract::ids::LensFacing;
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_core::fake::{BackendCall, FakeBackendControl};
use camera_core::{CameraHandle, CameraState};
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_service::CameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, start_camera};
use fasticamera::gpu_services::RenderStatusSource;
use fasticamera::raw_stream_services::RawStreamServices;
use fasticamera::video_recording::{
    ArmLifetime, ArmingTiming, CameraSetup, DualCamRequest, PhotoStreamRate, ProductVideoRecorder, VideoArmRequest,
    VideoPoolPlan,
};
use fasticamera::viewfinder_control::RenderControl;
use fasticamera::viewfinder_pacing_control::VideoPoolDemandControl;
use raw_frame_stream::{RawFrameStreamConfig, RawFrameStreamConfigError, VideoPoolDemand};
use render_loop::viewfinder::VideoProbeChainMode;
use video_contract::{
    StabilizationMode, StabilizationSettings, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution,
    VideoSourceFrame, resolve_video_profile,
};
use video_stabilization::{StabilizationLatencyBudgets, VideoOrientationHint};

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, RecordingPlatformBridge};

const STREAMING_WAIT: Duration = Duration::from_secs(5);

/// Пул кадров, фиксирующий потребность на начале потока (как настоящий `begin_stream`).
///
/// Базовый поток (`PHOTO`) начат с базой пула потока фото (`VideoPoolPlan::photo_baseline`): так боевая сборка
/// создаёт основной поток (`provision_photo_stream_baseline`), поэтому до первой установки потребности «действует» она.
pub struct LatchingPool {
    control: Arc<FakeBackendControl>,
    /// С чем создан поток `PHOTO`.
    photo_baseline: VideoPoolDemand,
    /// Каждая установка: сколько перенастроек камеры уже было и что поставили.
    sets: Mutex<Vec<(usize, VideoPoolDemand, Instant)>>,
}

impl LatchingPool {
    fn new(control: Arc<FakeBackendControl>, photo_baseline: VideoPoolDemand) -> Self {
        Self {
            control,
            photo_baseline,
            sets: Mutex::new(Vec::new()),
        }
    }

    /// Последняя поставленная потребность (то, что поток примет на СЛЕДУЮЩЕМ начале).
    pub fn pending(&self) -> VideoPoolDemand {
        self.sets
            .lock()
            .unwrap()
            .last()
            .map_or(self.photo_baseline, |(_, demand, _)| *demand)
    }

    /// Когда потребность ставили в последний раз.
    pub fn last_set_at(&self) -> Instant {
        self.sets
            .lock()
            .unwrap()
            .last()
            .map(|(_, _, at)| *at)
            .expect("потребность ни разу не ставили")
    }

    /// Потребность, которую застал поток, начатый `nth_configure`-й (с единицы) перенастройкой камеры: последняя
    /// установка, сделанная ДО неё. Установленное позже на этот поток не влияет.
    pub fn latched_by_configure(&self, nth_configure: usize) -> VideoPoolDemand {
        self.sets
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(configures_before, _, _)| *configures_before < nth_configure)
            .map_or(self.photo_baseline, |(_, demand, _)| *demand)
    }

    /// Потребность, которую застал ТЕКУЩИЙ поток (начатый последней перенастройкой).
    pub fn latched_by_current_stream(&self) -> VideoPoolDemand {
        self.latched_by_configure(configure_count(&self.control))
    }
}

impl VideoPoolDemandControl for LatchingPool {
    fn set_video_pool_demand(&self, demand: VideoPoolDemand) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStreamConfig::check_video_look_ahead_frames(demand.look_ahead_frames)?;
        RawFrameStreamConfig::check_video_in_flight_frames(demand.in_flight_frames)?;
        self.sets
            .lock()
            .unwrap()
            .push((configure_count(&self.control), demand, Instant::now()));
        Ok(())
    }
}

/// Сколько раз бэкенд камеры уже перенастраивали (каждая перенастройка начинает новый поток).
pub fn configure_count(control: &FakeBackendControl) -> usize {
    control
        .calls()
        .iter()
        .filter(|call| matches!(call, BackendCall::ConfigureSession { .. }))
        .count()
}

pub struct ArmRig {
    /// Держит поток движка камеры живым.
    _services: CameraServices,
    pub handle: CameraHandle,
    pub control: Arc<FakeBackendControl>,
    pub render: Arc<FakeRender>,
    pub pool: Arc<LatchingPool>,
    pub recorder: ProductVideoRecorder,
    /// Часы рекордера: тест двигает время сам.
    pub clock: Arc<FakeClock>,
    /// Платформа: её лента событий показывает, какие команды ушли в оболочку.
    pub platform: Arc<FakeShellPlatform>,
    /// План пула, с которым собран рекордер и «создан» базовый поток (единый источник базы потока `PHOTO`).
    pub plan: VideoPoolPlan,
}

impl ArmRig {
    /// Камера идёт потоком, рендер публикует диагностику видоискателя (есть наблюдаемая фаза пути).
    pub fn start() -> Self {
        Self::start_with(StabilizationLatencyBudgets::DEFAULT, ArmingTiming::default())
    }

    /// Поток `PHOTO` — `4:3 @ 30`, база пула считана для него; бюджеты `budgets` — из конфигурации запуска.
    pub fn start_with(budgets: StabilizationLatencyBudgets, timing: ArmingTiming) -> Self {
        let plan = VideoPoolPlan::new(budgets, PhotoStreamRate::MatchesFileRate(VideoFps::Fps30));
        Self::start_on_photo_stream(VideoFps::Fps30, plan, timing)
    }

    /// Поток `PHOTO` — `4:3` с частотой `photo_fps`; `plan` — то, что приложение считает базой этого потока.
    /// Расхождение между ними (например, план «без запаса») моделирует поток, созданный с меньшим пулом.
    pub fn start_on_photo_stream(photo_fps: VideoFps, plan: VideoPoolPlan, timing: ArmingTiming) -> Self {
        let control = FakeBackendControl::new();
        control.set_cameras(oneplus11_visible_cameras());
        let services = start_camera(
            &CameraConfig::default(),
            CameraBackendParts {
                factory: control.factory(),
                diagnostics: Arc::new(BackendDiagnostics::new(4)),
                raw_stream: RawStreamServices::detached(),
            },
        );
        let handle = services.running().expect("движок запущен").handle().clone();
        handle.enter_foreground().expect("вход на передний план");
        handle
            .wait_until_status(STREAMING_WAIT, |status| status.state.name() == "streaming")
            .expect("камера пошла потоком");
        // Базовый поток — как у превью фото (по умолчанию `4:3 @ 30`): видеорежиму другой частоты есть что
        // перенастраивать, а режиму с той же частотой — нет (`KeptAsIs`).
        let base = StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::FourByThree,
            frame_rate: TargetFrameRate::new(photo_fps.as_u32()).expect("частота потока фото"),
        };
        handle.configure(base).expect("базовый поток");
        handle
            .wait_until_status(STREAMING_WAIT, |status| match &status.state {
                CameraState::Streaming { stream } => stream.stream.frame_rate == base.frame_rate,
                _ => false,
            })
            .expect("базовый поток пошёл");

        let platform = Arc::new(FakeShellPlatform::new(32 * 1024 * 1024 * 1024));
        let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
        render.publish_viewfinder_diagnostics();
        let clock = Arc::new(FakeClock::new(1_000_000));
        let pool = Arc::new(LatchingPool::new(Arc::clone(&control), plan.photo_baseline()));
        let recorder = ProductVideoRecorder::new(
            Arc::new(RecordingPlatformBridge(Arc::clone(&platform))),
            Arc::clone(&platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            Arc::clone(&platform) as Arc<dyn shell_contract::still_media::ShutterSoundService>,
            Arc::clone(&render) as Arc<dyn RenderControl>,
            Arc::clone(&clock) as shell_contract::time_source::SharedTimeSource,
        )
        .with_camera(handle.clone())
        .with_video_pool_demand_control(Arc::clone(&pool) as Arc<dyn VideoPoolDemandControl>)
        .with_render_status(Arc::clone(&render) as Arc<dyn RenderStatusSource>)
        .with_video_pool_plan(plan)
        .with_arming_timing(timing);
        Self {
            _services: services,
            handle,
            control,
            render,
            pool,
            recorder,
            clock,
            platform,
            plan,
        }
    }

    pub fn configures(&self) -> usize {
        configure_count(&self.control)
    }
}

/// Запрос взвода `4K@60` с режимом стабилизации `mode` и ориентацией `orientation`.
pub fn video_arm_request(
    mode: StabilizationMode,
    setup: CameraSetup,
    orientation: VideoOrientationHint,
) -> VideoArmRequest {
    video_arm_request_at(VideoFps::Fps60, mode, setup, orientation)
}

/// Запрос взвода `4K` с частотой файла `fps`.
pub fn video_arm_request_at(
    fps: VideoFps,
    mode: StabilizationMode,
    setup: CameraSetup,
    orientation: VideoOrientationHint,
) -> VideoArmRequest {
    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps,
            stabilization: mode,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    VideoArmRequest {
        profile,
        stabilization: StabilizationSettings::default(),
        orientation,
        facing: LensFacing::Back,
        dual_cam: DualCamRequest::Off,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        source_frame: VideoSourceFrame::MatchesFile,
        setup,
        lifetime: ArmLifetime::UntilDisarm,
    }
}
