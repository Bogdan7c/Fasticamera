//! Сквозные хост-тесты продуктового оркестратора видеозаписи (`ProductVideoRecorder`).
//!
//! Проверяют:
//! * полный цикл `Start → Pause → Resume → Stop` с правильным порядком звука (`start` до `open`,
//!   `stop` ПОСЛЕ `finish`), `ForegroundService` (`begin` до `open`, `end` ПОСЛЕ `finish`),
//!   монотонным вычетом паузы и подавлением лишней хаптики (`SuppressedByRecording`);
//! * фото во время видеозаписи (`HEIF` и `JPEG`) с публикацией в `MediaStore` и `0` потерь видео;
//! * аварийное автосохранение `A2` при `ShellEvent::Paused` через [`EventRouter`] + [`VideoInterruptSignal`];
//! * отказ старта при малом свободном месте (`≤ 1 ГиБ`).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fasticamera::gpu_services::{RenderObservation, RenderStatusSource, ValidationState};
use fasticamera::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use render_loop::pacing::{PacingSnapshot, PacingVerdict};
use render_loop::still::StillCommandLog;
use render_loop::thread::{
    AdpfCommandLog, AdpfDiagnostics, BackendHealth, PresentTargetCommandLog, PresentTargetDiagnostics, RenderState,
    RenderStatus, ScreenWakeStatus,
};
use render_loop::viewfinder::{
    DualCamRenderConfig, VideoProbeCommand, VideoProbeCommandLog, VideoProbeCommandOutcome, VideoProbeCommandRecord,
    VideoStabilizationAttachConfig, VideoStillCaptureResult, VideoStillFormat, VideoStillKind, ViewfinderCommand,
    ViewfinderCommandLog,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::commands::{CommandOutcome, FrameRate, FrameRateOutcome, ScreenWake, ShellCommands};
use shell_contract::haptics::{
    HapticOutcome, HapticPattern, HapticRealizationKind, HapticRecordingMode, HapticsService,
};
use shell_contract::still_media::{
    EncodeError, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, JpegCompressor, MediaStoreError,
    MediaStoreService, PendingMedia, PendingMediaRequest, PublishedMedia, ShutterSoundService,
};
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoOutputTarget, VideoPauseUpdate, VideoRecorderFailure, VideoRecorderRuntimeState,
    VideoRecorderService, VideoRecorderSession, VideoRecorderSpec, VideoRecorderStats,
};
use video_output::ClockPort;

pub struct DummyWindow;
impl PlatformWindow for DummyWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }
}

pub fn fake_native_surface(generation: u64) -> NativeSurface {
    NativeSurface::new(SurfaceGeneration::new(generation), Box::new(DummyWindow))
}

pub struct FakeClock(AtomicU64);

impl FakeClock {
    pub fn new(start_ns: i64) -> Self {
        Self(AtomicU64::new(start_ns as u64))
    }

    pub fn advance_ms(&self, ms: u64) {
        self.0.fetch_add(ms * 1_000_000, Ordering::SeqCst);
    }
}

impl ClockPort for FakeClock {
    fn now_boottime(&self) -> BoottimeNanos {
        BoottimeNanos::from_nanos(self.0.load(Ordering::SeqCst) as i64)
    }
}

pub struct FakeShellPlatform {
    events: Mutex<Vec<String>>,
    recording_mode: Mutex<HapticRecordingMode>,
    free_bytes: AtomicU64,
    audio_permission: AtomicBool,
}

impl FakeShellPlatform {
    pub fn new(free_bytes: u64) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            recording_mode: Mutex::new(HapticRecordingMode::Normal),
            free_bytes: AtomicU64::new(free_bytes),
            audio_permission: AtomicBool::new(true),
        }
    }

    fn log(&self, msg: impl Into<String>) {
        self.events.lock().unwrap().push(msg.into());
    }

    pub fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

impl ShellCommands for FakeShellPlatform {
    fn request_camera_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn set_preferred_frame_rate(&self, _rate: FrameRate) -> FrameRateOutcome {
        FrameRateOutcome::Applied
    }
    fn open_system_gallery(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn keep_screen_on(&self, wake: ScreenWake) -> CommandOutcome {
        self.log(format!("wake:{wake:?}"));
        CommandOutcome::Queued
    }
}

impl HapticsService for FakeShellPlatform {
    fn play(&self, pattern: HapticPattern) -> HapticOutcome {
        let mode = *self.recording_mode.lock().unwrap();
        if mode == HapticRecordingMode::RecordingActive && pattern == HapticPattern::SelectionTick {
            return HapticOutcome::SuppressedByRecording;
        }
        HapticOutcome::Queued(HapticRealizationKind::Primitive)
    }

    fn set_recording_mode(&self, mode: HapticRecordingMode) {
        *self.recording_mode.lock().unwrap() = mode;
        self.log(format!("haptic_mode:{mode:?}"));
    }

    fn recording_mode(&self) -> HapticRecordingMode {
        *self.recording_mode.lock().unwrap()
    }
}

impl ShutterSoundService for FakeShellPlatform {
    fn play_shutter_sound(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn play_video_start_sound(&self) -> CommandOutcome {
        self.log("sound:video_start");
        CommandOutcome::Queued
    }
    fn play_video_stop_sound(&self) -> CommandOutcome {
        self.log("sound:video_stop");
        CommandOutcome::Queued
    }
}

pub struct FakeRecorderSession {
    platform: Arc<FakeShellPlatform>,
    spec: VideoRecorderSpec,
    surface_taken: bool,
    paused: bool,
}

impl VideoRecorderSession for FakeRecorderSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            return None;
        }
        self.surface_taken = true;
        Some(fake_native_surface(1))
    }

    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        match update {
            VideoPauseUpdate::Paused => {
                self.paused = true;
                self.platform.log("encoder:pause");
            }
            VideoPauseUpdate::Resumed { total_paused_offset_us } => {
                self.paused = false;
                self.platform.log(format!("encoder:resume:{total_paused_offset_us}"));
            }
        }
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        if self.paused {
            VideoRecorderRuntimeState::Paused
        } else {
            VideoRecorderRuntimeState::Running
        }
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        self.platform.log("encoder:finish");
        Ok(VideoRecorderStats {
            media_uri: Some("content://media/external/video/media/901".to_owned()),
            file_path: match &self.spec.target {
                VideoOutputTarget::FilePath { path } => Some(path.clone()),
                VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => None,
            },
            encoded_video_frames: 120,
            encoded_audio_frames: 90,
            reached_eos: true,
            file_size_bytes: 1_048_576,
            ..VideoRecorderStats::default()
        })
    }

    fn abort(self: Box<Self>) {
        self.platform.log("encoder:abort");
    }
}

impl VideoRecorderService for FakeShellPlatform {
    fn has_audio_permission(&self) -> bool {
        self.audio_permission.load(Ordering::SeqCst)
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        Ok(self.free_bytes.load(Ordering::SeqCst))
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        self.log("encoder:open");
        Ok(Box::new(FakeRecorderSession {
            platform: Arc::new(FakeShellPlatform {
                events: Mutex::new(Vec::new()),
                recording_mode: Mutex::new(HapticRecordingMode::Normal),
                free_bytes: AtomicU64::new(self.free_bytes.load(Ordering::SeqCst)),
                audio_permission: AtomicBool::new(true),
            }),
            spec: spec.clone(),
            surface_taken: false,
            paused: false,
        }))
    }

    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        self.log(format!("fg:start:{mic_usage:?}"));
        CommandOutcome::Queued
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        self.log("fg:stop");
        CommandOutcome::Queued
    }
}

// Чтобы finish/pause из сессии писались в общий лог, оборачиваем Arc<FakeShellPlatform>.
pub struct RecordingPlatformBridge(pub Arc<FakeShellPlatform>);

impl VideoRecorderService for RecordingPlatformBridge {
    fn has_audio_permission(&self) -> bool {
        self.0.has_audio_permission()
    }
    fn request_audio_permission(&self) -> CommandOutcome {
        self.0.request_audio_permission()
    }
    fn available_space_bytes(&self, target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        self.0.available_space_bytes(target)
    }
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        self.0.log("encoder:open");
        Ok(Box::new(FakeRecorderSession {
            platform: Arc::clone(&self.0),
            spec: spec.clone(),
            surface_taken: false,
            paused: false,
        }))
    }
    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        self.0.start_foreground_service(mic_usage)
    }
    fn stop_foreground_service(&self) -> CommandOutcome {
        self.0.stop_foreground_service()
    }
}

pub struct FakeRender {
    pub log: Arc<FakeShellPlatform>,
    pub status: Mutex<RenderStatus>,
    pub last_attach_stabilization: Mutex<Option<Option<VideoStabilizationAttachConfig>>>,
    pub reject_attach: AtomicBool,
    pub dual_cam_configs: Mutex<Vec<DualCamRenderConfig>>,
}

impl FakeRender {
    pub fn new(log: Arc<FakeShellPlatform>) -> Self {
        let status = RenderStatus {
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
            backend: BackendHealth {
                live_objects: 0,
                live_objects_by_kind: Default::default(),
                validation_errors: 0,
                validation_warnings: 0,
                detach_failures: 0,
                known_deviations: Default::default(),
                camera: None,
                viewfinder: None,
                still: None,
            },
            frame_rate_request: None,
            screen_wake: ScreenWakeStatus {
                requested: ScreenWake::AllowSleep,
                last_outcome: None,
                commands_sent: 0,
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
        };
        Self {
            log,
            status: Mutex::new(status),
            last_attach_stabilization: Mutex::new(None),
            reject_attach: AtomicBool::new(false),
            dual_cam_configs: Mutex::new(Vec::new()),
        }
    }
}

impl RenderControl for FakeRender {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery {
        if let RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(cfg)) = adjustment {
            self.dual_cam_configs.lock().unwrap().push(cfg);
        }
        ControlDelivery::Delivered
    }
    fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        let mut status = self.status.lock().unwrap();
        let kind = command.kind();
        status.video_probe_commands.applied += 1;
        match command {
            VideoProbeCommand::Attach(req) => {
                *self.last_attach_stabilization.lock().unwrap() = Some(req.stabilization);
                if self.reject_attach.load(Ordering::SeqCst) {
                    status.video_probe_commands.rejected += 1;
                    return ControlDelivery::RenderGone;
                }
                self.log.log("render:attach");
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.active = true;
                }
            }
            VideoProbeCommand::Detach => {
                self.log.log("render:detach");
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.active = false;
                }
            }
            VideoProbeCommand::Pause => {
                self.log.log("render:pause");
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.paused = true;
                }
            }
            VideoProbeCommand::Resume { paused_offset_ns } => {
                self.log.log(format!("render:resume:{paused_offset_ns}"));
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.paused = false;
                    vf.video_probe.paused_offset_ns = paused_offset_ns;
                }
            }
            VideoProbeCommand::SetViewAssist(mode) => {
                self.log.log(format!("render:view_assist:{mode:?}"));
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.view_assist = mode;
                }
            }
            VideoProbeCommand::CaptureVideoStill(req) => {
                self.log.log("render:capture_still");
                let kind_out = match req.format {
                    VideoStillFormat::Heif { .. } => VideoStillKind::Heif,
                    VideoStillFormat::Jpeg => VideoStillKind::Jpeg,
                };
                let _ = req.responder.send(Ok(VideoStillCaptureResult {
                    kind: kind_out,
                    width: 1920,
                    height: 1080,
                    rgba_bytes: if kind_out == VideoStillKind::Jpeg {
                        vec![200_u8; 1920 * 1080 * 4]
                    } else {
                        Vec::new()
                    },
                    sensor_timestamp_nanos: 5_000_000_000,
                    sequence: 77,
                }));
            }
        }
        status.video_probe_commands.applied += 1;
        status.video_probe_commands.last = Some(VideoProbeCommandRecord {
            kind,
            outcome: VideoProbeCommandOutcome::Applied,
        });
        ControlDelivery::Delivered
    }
}

impl RenderStatusSource for FakeRender {
    fn observe(&self) -> RenderObservation {
        RenderObservation::Live {
            status: Box::new(self.status.lock().unwrap().clone()),
            validation: ValidationState::Disabled,
        }
    }
}

pub struct FakePendingMedia {
    uri: String,
    bytes: Mutex<Vec<u8>>,
    pub published: Arc<Mutex<Vec<String>>>,
}

impl PendingMedia for FakePendingMedia {
    fn uri(&self) -> &str {
        &self.uri
    }
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), MediaStoreError> {
        self.bytes.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    }
    fn publish(self: Box<Self>) -> Result<PublishedMedia, MediaStoreError> {
        self.published.lock().unwrap().push(self.uri.clone());
        Ok(PublishedMedia { uri: self.uri })
    }
    fn discard(self: Box<Self>) {}
}

pub struct FakeStillPlatform {
    pub published: Arc<Mutex<Vec<String>>>,
}

impl FakeStillPlatform {
    pub fn new() -> Self {
        Self {
            published: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl MediaStoreService for FakeStillPlatform {
    fn create_pending(&self, request: &PendingMediaRequest) -> Result<Box<dyn PendingMedia>, MediaStoreError> {
        Ok(Box::new(FakePendingMedia {
            uri: format!("content://media/external/images/media/{}", request.display_name),
            bytes: Mutex::new(Vec::new()),
            published: Arc::clone(&self.published),
        }))
    }
}

pub struct FakeHeifSession;
impl HeifSurfaceEncoder for FakeHeifSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        Some(fake_native_surface(2))
    }
    fn finish(self: Box<Self>, _timeout: Duration) -> Result<(), EncodeError> {
        Ok(())
    }
    fn abort(self: Box<Self>) {}
}

impl HeifEncoderService for FakeStillPlatform {
    fn open(
        &self,
        _target: &dyn PendingMedia,
        _settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        Ok(Box::new(FakeHeifSession))
    }
}

impl JpegCompressor for FakeStillPlatform {
    fn compress(&self, rgba: &[u8], width: u32, height: u32, _quality: u8) -> Result<Vec<u8>, EncodeError> {
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
    }
}
