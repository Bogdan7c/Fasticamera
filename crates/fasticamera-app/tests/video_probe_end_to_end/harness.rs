//! Общий каркас и фейки для сквозных тестов сценария `video-probe` (06a).

use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camera_android::{BackendDiagnostics, CpuAccessProbe};
use camera_core::fake::FakeBackendControl;
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_screen_config::CameraScreenConfig;
use fasticamera::camera_service::BackendDiagnosticsSource;
use fasticamera::camera_wiring::{CameraBackendParts, CameraLinks, start_camera_with_links};
use fasticamera::capture_backend::CaptureWiring;
use fasticamera::clock_offset::PortClocks;
use fasticamera::event_router::{EventRouter, RouterParts};
use fasticamera::gpu_services::{
    AhbCheckRequest, AhbCheckResult, FenceCheckRequest, FenceCheckResult, GpuDiagnostics, GpuServices,
    RenderObservation, RenderStatusSource, ValidationState,
};
use fasticamera::power_measurement::config::PowerMeasurementConfig;
use fasticamera::raw_stream_services::{RawStreamCounterSource, RawStreamServices};
use fasticamera::render_route::HoldAndConfirmRoute;
use fasticamera::scenario::observing::{
    PlatformFacts, ScenarioOutput, ShellServices, StageLine, ThermalListenerReport,
};
use fasticamera::scenario::{Scenario, ScenarioConfig, ScenarioReport};
use fasticamera::video_probe_config::VideoProbeConfig;
use fasticamera::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use isp_vulkan::viewfinder::IspStageSet;
use raw_frame_stream::RawStreamCounters;
use render_loop::camera_diagnostics::CameraStreamDiagnostics;
use render_loop::config::RenderLoopConfig;
use render_loop::pacing::{PacingSnapshot, PacingVerdict};
use render_loop::still::StillCommandLog;
use render_loop::thread::{
    AdpfCommandLog, AdpfDiagnostics, PresentTargetCommandLog, PresentTargetDiagnostics, RenderState, RenderStatus,
    ScreenWakeStatus,
};
use render_loop::ui_overlay::UiOverlayCommand;
use render_loop::viewfinder::{
    EffectivePlacement, GpuWorkSuppression, HeadroomBenchDiagnostics, StatisticsDiagnostics, VideoDenoiseProfile,
    VideoProbeChainMode, VideoProbeCommand, VideoProbeCommandKind, VideoProbeCommandLog, VideoProbeCommandOutcome,
    VideoProbeCommandRecord, VideoProbeDropEvent, VideoProbeSinkDiagnostics, VideoProbeSubmittedStamp,
    ViewfinderColorSpace, ViewfinderCommandLog, ViewfinderCounters, ViewfinderDiagnostics, ViewfinderExtent,
    ViewfinderGpuTimes, ViewfinderPainter, ViewfinderStorage, WhiteBalanceDiagnostics,
};
use shell_contract::commands::{CommandOutcome, FrameRate, FrameRateOutcome, ScreenWake, ShellCommands};
use shell_contract::diagnostics::{ShellCounters, ShellDiagnostics};
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::{ShellEventSender, ShellQueueConfig, shell_event_channel};
use shell_contract::gravity::GravitySubscription;
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticsService};
use shell_contract::motion::{
    GyroRequest, GyroSubscription, MotionSource, OrientationSubscription, SensorRate, SensorSourceError,
};
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptService};
use shell_contract::power::fake::FakePowerSource;
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};
use shell_contract::thermal_policy::{ThermalPolicy, ThermalPolicyConfig};
use shell_contract::time_source::SystemTimeSource;
use shell_contract::video_probe::{
    VideoProbeDropReason, VideoProbeFailure, VideoProbeRecorderService, VideoProbeRuntimeState, VideoProbeSession,
    VideoProbeSpec, VideoProbeTrackStats,
};
use shell_contract::vsync::{VsyncSource, VsyncSourceError, VsyncSubscription};

pub(crate) struct FakeWindow;
impl PlatformWindow for FakeWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }
}

pub(crate) struct StaticDiagnostics(pub(crate) Arc<BackendDiagnostics>);
impl BackendDiagnosticsSource for StaticDiagnostics {
    fn snapshot(&self) -> camera_android::DiagnosticsSnapshot {
        self.0.snapshot()
    }
}

pub(crate) struct ZeroStreamCounters;
impl RawStreamCounterSource for ZeroStreamCounters {
    fn counters(&self) -> RawStreamCounters {
        RawStreamCounters::default()
    }

    fn hub_lock_counters(&self) -> raw_frame_stream::HubLockCounters {
        raw_frame_stream::HubLockCounters::default()
    }
}

pub(crate) struct NullGpuDiag;
impl GpuDiagnostics for NullGpuDiag {
    fn ahb_roundtrips(&self, _: &[AhbCheckRequest], _: &mut dyn FnMut(&AhbCheckRequest)) -> Vec<AhbCheckResult> {
        Vec::new()
    }
    fn fence_order(&self, _: FenceCheckRequest) -> FenceCheckResult {
        FenceCheckResult::Failed {
            reason: "unused".to_owned(),
        }
    }
}

#[derive(Default)]
pub(crate) struct OutputLog {
    pub(crate) stages: Mutex<Vec<StageLine>>,
    pub(crate) results: Mutex<Vec<ScenarioReport>>,
}

impl ScenarioOutput for OutputLog {
    fn stage(&mut self, line: StageLine) {
        self.stages.lock().expect("lock").push(line);
    }
    fn result(&mut self, report: ScenarioReport) {
        self.results.lock().expect("lock").push(report);
    }
    fn repeat_last_result(&mut self) -> fasticamera::scenario::observing::RepeatOutcome {
        fasticamera::scenario::observing::RepeatOutcome::NothingToRepeat
    }
}

pub(crate) struct SharedOutput(pub(crate) Arc<OutputLog>);
impl ScenarioOutput for SharedOutput {
    fn stage(&mut self, line: StageLine) {
        self.0.stages.lock().expect("lock").push(line);
    }
    fn result(&mut self, report: ScenarioReport) {
        self.0.results.lock().expect("lock").push(report);
    }
    fn repeat_last_result(&mut self) -> fasticamera::scenario::observing::RepeatOutcome {
        fasticamera::scenario::observing::RepeatOutcome::NothingToRepeat
    }
}

pub(crate) struct DummyShell {
    pub(crate) thermal: Mutex<ThermalStatus>,
}
impl Default for DummyShell {
    fn default() -> Self {
        Self {
            thermal: Mutex::new(ThermalStatus::None),
        }
    }
}
impl ShellCommands for DummyShell {
    fn request_camera_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn set_preferred_frame_rate(&self, _: FrameRate) -> FrameRateOutcome {
        FrameRateOutcome::Applied
    }
    fn open_system_gallery(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn keep_screen_on(&self, _: ScreenWake) -> CommandOutcome {
        CommandOutcome::Queued
    }
}
impl HapticsService for DummyShell {
    fn play(&self, _: HapticPattern) -> HapticOutcome {
        HapticOutcome::Unsupported
    }
}
impl OperatorPromptService for DummyShell {
    fn show(&self, _: &OperatorPrompt) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn clear(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}
impl MotionSource for DummyShell {
    fn start_gyro(&self, _: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "gyro" })
    }
    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
    }
    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "gravity" })
    }
}
impl ThermalSource for DummyShell {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        Ok(*self.thermal.lock().expect("lock"))
    }
    fn headroom(&self, forecast: HeadroomForecast) -> ThermalHeadroom {
        let _ = forecast;
        ThermalHeadroom::Unavailable
    }
}
impl ShellDiagnostics for DummyShell {
    fn counters(&self) -> ShellCounters {
        ShellCounters::default()
    }
}
impl VsyncSource for DummyShell {
    fn start_vsync(&self) -> Result<VsyncSubscription, VsyncSourceError> {
        Err(VsyncSourceError::NoLooper)
    }
}
impl PlatformFacts for DummyShell {
    fn thermal_listener(&self) -> ThermalListenerReport {
        ThermalListenerReport::Registered
    }
    fn has_vibrator(&self) -> bool {
        true
    }
}

/// Управляемый статус + контроль рендера: имитирует доставку Attach/Detach и накопление кадров кодера.
pub(crate) struct FakeRender {
    pub(crate) status: Mutex<RenderStatus>,
    pub(crate) events_log: Arc<Mutex<Vec<String>>>,
}

impl FakeRender {
    pub(crate) fn new(events_log: Arc<Mutex<Vec<String>>>) -> Self {
        let mut status = base_render_status();
        status.backend.camera = Some(CameraStreamDiagnostics {
            camera_frames_presented: 10,
            ..CameraStreamDiagnostics::default()
        });
        status.backend.viewfinder = Some(base_viewfinder());
        Self {
            status: Mutex::new(status),
            events_log,
        }
    }

    pub(crate) fn bump_viewfinder_frame(&self) {
        let mut status = self.status.lock().expect("lock");
        if let Some(cam) = status.backend.camera.as_mut() {
            cam.camera_frames_presented += 1;
        }
    }

    pub(crate) fn push_probe_frames(&self, count: u64, busy_drops: u64) {
        let mut status = self.status.lock().expect("lock");
        if let Some(cam) = status.backend.camera.as_mut() {
            cam.camera_frames_presented += count;
        }
        if let Some(vf) = status.backend.viewfinder.as_mut() {
            let start_seq = u64::try_from(vf.video_probe.submitted_stamps.len()).unwrap_or(0) + 1;
            for i in 0..count {
                let seq = start_seq + i;
                let ts = 10_000_000_000 + i64::try_from(seq).unwrap_or(0) * 16_666_667;
                vf.video_probe.frames_composed += 1;
                if vf.video_probe.chain_mode == Some(VideoProbeChainMode::UnifiedVideoIsp) {
                    vf.video_probe.unified_frames_rendered += 1;
                    vf.video_probe.video_isp_gpu_us_last = Some(1_250);
                }
                vf.video_probe.submitted_stamps.push(VideoProbeSubmittedStamp {
                    seq,
                    present_id: u32::try_from(seq).unwrap_or(1),
                    sensor_timestamp_ns: ts,
                });
            }
            let drop_start = u64::try_from(vf.video_probe.drop_events.len()).unwrap_or(0) + 1;
            for j in 0..busy_drops {
                let seq = drop_start + j;
                vf.video_probe.drops_encoder_busy += 1;
                vf.video_probe.drop_events.push(VideoProbeDropEvent {
                    seq,
                    sensor_timestamp_ns: Some(20_000_000_000),
                    sequence: Some(seq),
                    reason: VideoProbeDropReason::EncoderBusy,
                });
            }
        }
    }
}

impl RenderStatusSource for FakeRender {
    fn observe(&self) -> RenderObservation {
        RenderObservation::Live {
            status: Box::new(self.status.lock().expect("lock").clone()),
            validation: ValidationState::Disabled,
        }
    }
}

impl RenderControl for FakeRender {
    fn adjust(&self, _: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn ui_overlay(&self, _: UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        let mut status = self.status.lock().expect("lock");
        let command = match command {
            VideoProbeCommand::CaptureVideoStill(req) => {
                self.events_log
                    .lock()
                    .expect("log")
                    .push("render_video_still".to_owned());
                let kind = match req.format {
                    render_loop::viewfinder::VideoStillFormat::Heif { .. } => {
                        render_loop::viewfinder::VideoStillKind::Heif
                    }
                    render_loop::viewfinder::VideoStillFormat::Jpeg => render_loop::viewfinder::VideoStillKind::Jpeg,
                };
                let _ = req.responder.send(Ok(render_loop::viewfinder::VideoStillCaptureResult {
                    kind,
                    width: 1920,
                    height: 1080,
                    pixels: if kind == render_loop::viewfinder::VideoStillKind::Jpeg {
                        render_loop::viewfinder::VideoStillPixels::owned_rgba8(
                            1920,
                            1080,
                            vec![128_u8; 1920 * 1080 * 4],
                        )
                        .expect("размер кадра")
                    } else {
                        render_loop::viewfinder::VideoStillPixels::InEncoderSurface
                    },
                    sensor_timestamp_nanos: 1_000_000_000,
                    sequence: 1,
                }));
                status.video_probe_commands.applied += 1;
                status.video_probe_commands.last = Some(VideoProbeCommandRecord {
                    kind: VideoProbeCommandKind::CaptureVideoStill,
                    outcome: VideoProbeCommandOutcome::Applied,
                });
                return ControlDelivery::Delivered;
            }
            other => other,
        };
        let kind = match &command {
            VideoProbeCommand::Arm(spec) => {
                self.events_log.lock().expect("log").push("render_arm".to_owned());
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.chain_mode = Some(spec.chain_mode);
                    vf.video_probe.video_output_extent = Some(spec.target_extent);
                    vf.video_probe.video_denoise_profile = (spec.chain_mode == VideoProbeChainMode::UnifiedVideoIsp)
                        .then_some(VideoDenoiseProfile::Video4k60);
                }
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::Arm
            }
            VideoProbeCommand::AttachEncoder(_) => {
                self.events_log.lock().expect("log").push("render_attach".to_owned());
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.active = true;
                    vf.video_probe.display_timing_supported = true;
                }
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::AttachEncoder
            }
            VideoProbeCommand::DetachEncoder { .. } => {
                self.events_log.lock().expect("log").push("render_detach".to_owned());
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.active = false;
                }
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::DetachEncoder
            }
            VideoProbeCommand::Disarm => {
                self.events_log.lock().expect("log").push("render_disarm".to_owned());
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::Disarm
            }
            VideoProbeCommand::Pause { .. } => {
                self.events_log.lock().expect("log").push("render_pause".to_owned());
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.paused = true;
                }
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::Pause
            }
            VideoProbeCommand::Resume { paused_offset, .. } => {
                self.events_log.lock().expect("log").push("render_resume".to_owned());
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.paused = false;
                    vf.video_probe.paused_offset_ns = paused_offset.as_nanos();
                }
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::Resume
            }
            VideoProbeCommand::SetViewAssist(mode) => {
                self.events_log
                    .lock()
                    .expect("log")
                    .push("render_view_assist".to_owned());
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.view_assist = *mode;
                }
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::SetViewAssist
            }
            VideoProbeCommand::SetLiveOrientation(_) => {
                self.events_log
                    .lock()
                    .expect("log")
                    .push("render_live_orientation".to_owned());
                status.video_probe_commands.applied += 1;
                VideoProbeCommandKind::SetLiveOrientation
            }
            // `CaptureVideoStill` обработан выше: ответчик потребляется по значению.
            VideoProbeCommand::CaptureVideoStill(_) => VideoProbeCommandKind::CaptureVideoStill,
            // Границы RAW-сцены этот стенд не проверяет (их гоняет `scene_recording_end_to_end` на настоящем
            // рендере): подделка принимает команду и ничего не меняет.
            VideoProbeCommand::SceneBoundary { .. } => VideoProbeCommandKind::SceneBoundary,
            VideoProbeCommand::SceneFinished { .. } => VideoProbeCommandKind::SceneFinished,
        };
        status.video_probe_commands.last = Some(VideoProbeCommandRecord {
            kind,
            outcome: VideoProbeCommandOutcome::Applied,
        });
        if kind == VideoProbeCommandKind::AttachEncoder {
            // Настоящий рендер отвечает на подключение кодера собственной записью журнала (цель строится на служебном
            // потоке): приложение ждёт именно её.
            status.video_probe_commands.attach_completions += 1;
            status.video_probe_commands.last_attach_encoder = Some(VideoProbeCommandOutcome::Applied);
        }
        ControlDelivery::Delivered
    }
}

pub(crate) struct FakeRecorderService {
    pub(crate) has_audio: Arc<AtomicBool>,
    pub(crate) open_error: Option<VideoProbeFailure>,
    pub(crate) poll_failure: Arc<Mutex<Option<VideoProbeFailure>>>,
    pub(crate) events_log: Arc<Mutex<Vec<String>>>,
}

struct FakeSession {
    surface: Option<NativeSurface>,
    poll_failure: Arc<Mutex<Option<VideoProbeFailure>>>,
    events_log: Arc<Mutex<Vec<String>>>,
    stats: VideoProbeTrackStats,
}

impl VideoProbeSession for FakeSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.surface.take()
    }

    fn poll_state(&self) -> VideoProbeRuntimeState {
        match self.poll_failure.lock().expect("lock").clone() {
            Some(err) => VideoProbeRuntimeState::Failed(err),
            None => VideoProbeRuntimeState::Running,
        }
    }

    fn finish(self: Box<Self>, _: Duration) -> Result<VideoProbeTrackStats, VideoProbeFailure> {
        self.events_log.lock().expect("log").push("session_finish".to_owned());
        Ok(self.stats)
    }

    fn abort(self: Box<Self>) {
        self.events_log.lock().expect("log").push("session_abort".to_owned());
    }
}

impl VideoProbeRecorderService for FakeRecorderService {
    fn has_audio_permission(&self) -> bool {
        self.has_audio.load(Ordering::SeqCst)
    }
    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn open(&self, spec: &VideoProbeSpec) -> Result<Box<dyn VideoProbeSession>, VideoProbeFailure> {
        if let Some(err) = &self.open_error {
            return Err(err.clone());
        }
        self.events_log.lock().expect("log").push("session_open".to_owned());
        let _ = std::fs::write(&spec.output_path, b"ftypfake");
        Ok(Box::new(FakeSession {
            surface: Some(NativeSurface::new(SurfaceGeneration::new(0), Box::new(FakeWindow))),
            poll_failure: Arc::clone(&self.poll_failure),
            events_log: Arc::clone(&self.events_log),
            stats: VideoProbeTrackStats {
                encoded_video_frames: 6,
                encoded_audio_frames: if matches!(
                    spec.audio,
                    shell_contract::video_probe::VideoProbeAudioMode::Aac { .. }
                ) {
                    4
                } else {
                    0
                },
                video_raw_pts_us: (1..=6).map(|seq| 10_000_000 + seq * 16_667).collect(),
                audio_timestamps_available: 4,
                origin_boottime_ns: Some(10_000_000_000),
                reached_eos: true,
                ..VideoProbeTrackStats::default()
            },
        }))
    }
}

pub(crate) struct TestRouterRig {
    pub(crate) router: EventRouter,
    pub(crate) sender: ShellEventSender,
    pub(crate) output: Arc<OutputLog>,
    pub(crate) shell: Arc<DummyShell>,
    pub(crate) render: Arc<FakeRender>,
    pub(crate) _cam_control: Arc<FakeBackendControl>,
    pub(crate) events_log: Arc<Mutex<Vec<String>>>,
}

pub(crate) fn build_router(
    probe_cfg: VideoProbeConfig,
    power_cfg: PowerMeasurementConfig,
    power_source: Arc<FakePowerSource>,
    has_audio: bool,
    open_error: Option<VideoProbeFailure>,
    poll_failure: Arc<Mutex<Option<VideoProbeFailure>>>,
) -> TestRouterRig {
    let events_log = Arc::new(Mutex::new(Vec::new()));
    let cam_control = FakeBackendControl::new();
    let cam_diag = Arc::new(BackendDiagnostics::new(16));
    let mut cam_cfg = CameraConfig::default();
    cam_cfg.viewfinder_autostart.enabled = false;
    cam_cfg.scenarios.viewfinder.viewfinder_settle_ms = 5;
    cam_cfg.scenarios.power = power_cfg;
    cam_cfg.scenarios.video_probe = probe_cfg;
    let camera = start_camera_with_links(
        &cam_cfg,
        CameraBackendParts {
            factory: cam_control.factory(),
            diagnostics: Arc::new(StaticDiagnostics(cam_diag)),
            raw_stream: RawStreamServices::new(
                Arc::new(ZeroStreamCounters),
                CpuAccessProbe::disarmed(),
                Arc::new(PortClocks::system()),
                cam_cfg.raw_stream.clone(),
            ),
        },
        CameraLinks::default(),
        SystemTimeSource::shared(),
    );

    let (sender, events) = shell_event_channel(ShellQueueConfig::default()).expect("channel");
    let output = Arc::new(OutputLog::default());
    let shell = Arc::new(DummyShell::default());
    let render = Arc::new(FakeRender::new(Arc::clone(&events_log)));
    let recorder = Arc::new(FakeRecorderService {
        has_audio: Arc::new(AtomicBool::new(has_audio)),
        open_error,
        poll_failure,
        events_log: Arc::clone(&events_log),
    });

    let services = ShellServices {
        commands: Arc::clone(&shell) as Arc<_>,
        haptics: Arc::clone(&shell) as Arc<_>,
        operator_prompt: Arc::clone(&shell) as Arc<_>,
        motion: Arc::clone(&shell) as Arc<_>,
        thermal: Arc::clone(&shell) as Arc<_>,
        diagnostics: Arc::clone(&shell) as Arc<_>,
        vsync: Arc::clone(&shell) as Arc<_>,
        facts: Arc::clone(&shell) as Arc<_>,
        power: power_source,
        video_probe: Some(recorder),
        video_recorder: None,
        audio_capture: None,
        shutter_sound: None,
        video_still: None,
        saf_storage: None,
    };
    let (router, starter) = EventRouter::new(RouterParts {
        events,
        services,
        thermal_policy: Arc::new(ThermalPolicy::new(ThermalPolicyConfig::default()).expect("policy")),
        scenario_config: ScenarioConfig::default(),
        gyro_request: GyroRequest {
            rate: SensorRate::new(NonZeroU32::new(400).expect("rate")),
            retained: Duration::from_secs(1),
        },
        output: Box::new(SharedOutput(Arc::clone(&output))),
        route: Box::new(HoldAndConfirmRoute::new()),
        gpu: GpuServices::new(
            Arc::clone(&render) as Arc<dyn RenderStatusSource>,
            Arc::new(NullGpuDiag),
            RenderLoopConfig::default(),
            Arc::clone(&render) as Arc<dyn RenderControl>,
        ),
        camera,
        camera_screen: CameraScreenConfig {
            enabled: false,
            ..CameraScreenConfig::default()
        },
        capture: CaptureWiring::Fake,
        look: None,
        settings: None,
        scene_recording: None,
        time: SystemTimeSource::shared(),
    });
    let video_probe = Scenario::parse("video-probe").expect("video-probe scenario");
    starter
        .start(video_probe.observing().expect("observing"))
        .expect("start");
    sender.send(ShellEvent::Resumed);
    TestRouterRig {
        router,
        sender,
        output,
        shell,
        render,
        _cam_control: cam_control,
        events_log,
    }
}

pub(crate) fn step_until_named(
    label: &str,
    router: &mut EventRouter,
    render: &FakeRender,
    output: &OutputLog,
    cond: impl Fn() -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() && Instant::now() < deadline {
        render.bump_viewfinder_frame();
        let _ = router.step(Duration::from_millis(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    if !cond() {
        let stages = output.stages.lock().expect("stages");
        let results = output.results.lock().expect("results");
        panic!("таймаут ожидания '{label}'; stages={stages:?}; results={results:?}");
    }
}

fn base_render_status() -> RenderStatus {
    RenderStatus {
        state: RenderState::Presenting,
        generation: Some(SurfaceGeneration::new(1)),
        frames_presented: 60,
        acquire_timeouts: 0,
        ticks_skipped_unchanged: 0,
        recreations: 0,
        surfaces_attached: 1,
        releases_confirmed: 0,
        last_release_latency: None,
        stale_changes: 0,
        backend_errors: 0,
        last_backend_error: None,
        pacing: PacingSnapshot {
            intervals: 60,
            histogram: [0, 60, 0, 0, 0, 0, 0, 0],
            misses: 0,
            miss_ratio: 0.0,
            observed_span: Duration::from_secs(1),
            timing_gaps: 0,
            frames_covered: 61,
            rejected_out_of_order: 0,
            verdict: PacingVerdict::Passed,
        },
        pacing_refresh_period: Duration::from_secs_f64(1.0 / 60.0),
        display: None,
        backend: Default::default(),
        frame_rate_request: Some(FrameRateOutcome::Applied),
        screen_wake: ScreenWakeStatus {
            requested: ScreenWake::KeepOn,
            last_outcome: Some(CommandOutcome::Queued),
            commands_sent: 1,
        },
        fault: None,
        recent_presentations: Vec::new(),
        present_target: PresentTargetDiagnostics::default(),
        present_target_commands: PresentTargetCommandLog::default(),
        viewfinder_commands: ViewfinderCommandLog::default(),
        still_commands: StillCommandLog::default(),
        adpf: AdpfDiagnostics::default(),
        adpf_commands: AdpfCommandLog::default(),
        video_probe_commands: VideoProbeCommandLog::default(),
        video_path_timing: Default::default(),
    }
}

fn base_viewfinder() -> ViewfinderDiagnostics {
    ViewfinderDiagnostics {
        painter: ViewfinderPainter::Isp,
        mosaic_path: Default::default(),
        preview_scale: Default::default(),
        denoise: Default::default(),
        placement: EffectivePlacement::Configured(render_loop::config::ViewfinderPlacement::default()),
        stages: IspStageSet::ALL,
        look: Arc::new(look_contract::LookSettings::NEUTRAL),
        tone_base: look_contract::ToneBaseModel::Agx,
        scopes: Default::default(),
        gpu_work_suppression: GpuWorkSuppression::NONE,
        pipeline_variants: Default::default(),
        display_color_space: Some(ViewfinderColorSpace::DisplayP3),
        storage: Some(ViewfinderStorage::TenBitUnorm),
        output_extent: Some(ViewfinderExtent {
            width: 2048,
            height: 1152,
        }),
        gpu_time: ViewfinderGpuTimes::default(),
        counters: ViewfinderCounters::default(),
        headroom: HeadroomBenchDiagnostics::default(),
        white_balance: WhiteBalanceDiagnostics::idle(),
        auto_exposure: None,
        statistics: Some(StatisticsDiagnostics {
            every_n_frames: 1,
            requested: 0,
            skipped_by_period: 0,
        }),
        ui_overlay: Default::default(),
        continuity: Default::default(),
        video_probe: VideoProbeSinkDiagnostics::default(),
    }
}
