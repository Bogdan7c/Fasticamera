//! Адаптеры портов `video-output` и продуктовый оркестратор записи видео [`ProductVideoRecorder`].
//!
//! Связывает воедино:
//! * нейтральный координатор [`VideoRecordingCoordinator`] (state machine, паузы, лимит места A4);
//! * платформенный мост [`VideoRecorderService`] (`MediaCodec` + `MediaMuxer` + `ForegroundService`);
//! * поток рендера (`VideoProbeCommand::Attach/Pause/Resume/Detach/CaptureVideoStill`);
//! * движок камеры (`VideoRecordingActivity::Active/Inactive` для `Torch Auto` A3);
//! * звук старта/стопа (`ShutterSoundService`, заглушается при беззвучном режиме и не лезет в аудиодорожку);
//! * тихую хаптику (`HapticsService::set_recording_mode`) и запрет сна экрана (`ScreenWake::KeepOn`).

use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use camera_contract::flash::VideoRecordingActivity;
use camera_core::CameraHandle;
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{
    VideoProbeAttachRequest, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoViewAssistMode,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::commands::{ScreenWake, ShellCommands};
use shell_contract::haptics::{HapticRecordingMode, HapticsService};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::surface::NativeSurface;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoAudioTrackSpec, VideoCodecKind, VideoOutputTarget, VideoPauseUpdate, VideoRecorderColor,
    VideoRecorderFailure, VideoRecorderRuntimeState, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec,
};
use video_contract::{
    AudioChannelLayout, AudioFormat, AudioRecordingConfig, LowSpaceWarningThreshold, RecordingState,
    ResolvedVideoProfile, SpaceStatus, StorageDestination, VideoCodec, VideoColorProfile, VideoRecordingTelemetry,
    VideoStopReason, ViewAssistMode,
};
use video_output::{
    ActiveVideoEncoder, AudioGuardMode, ClockPort, CoordinatorAction, CoordinatorError, CoordinatorPhase,
    EncoderHealth, EncoderPauseState, LifecycleGuardPort, PauseOutcome, SavedRecording, StoragePortError,
    VideoEncoderPort, VideoEncoderPortError, VideoRecordingCoordinator, VideoSessionOpenRequest,
};

use super::lifecycle::VideoInterruptSignal;
use super::still_worker::{
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStillPlatformServices, start_video_still,
};
use crate::clock_offset::SystemClocks;
use crate::gpu_services::{RenderObservation, RenderStatusSource};
use crate::viewfinder_control::{ControlDelivery, RenderControl};

const AUDIO_START_MUTE_MS: u32 = 250;
const DEFAULT_HDR_PEAK_NITS: u16 = 1000;
const RENDER_DETACH_TIMEOUT: Duration = Duration::from_secs(3);

/// Часы `CLOCK_BOOTTIME` поверх [`crate::clock_offset::SystemClocks`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemBoottimeClock;

impl ClockPort for SystemBoottimeClock {
    fn now_boottime(&self) -> BoottimeNanos {
        SystemClocks::now_boottime().unwrap_or(BoottimeNanos::from_nanos(0))
    }
}

/// Адаптер платформенного `ForegroundService` + удержания экрана + тихой хаптики для `video-output`.
pub struct ShellLifecycleGuard {
    recorder: Arc<dyn VideoRecorderService>,
    commands: Arc<dyn ShellCommands>,
    haptics: Arc<dyn HapticsService>,
}

impl ShellLifecycleGuard {
    pub fn new(
        recorder: Arc<dyn VideoRecorderService>,
        commands: Arc<dyn ShellCommands>,
        haptics: Arc<dyn HapticsService>,
    ) -> Self {
        Self {
            recorder,
            commands,
            haptics,
        }
    }
}

impl LifecycleGuardPort for ShellLifecycleGuard {
    fn begin_recording_guard(&self, audio: AudioGuardMode) {
        let mic = match audio {
            AudioGuardMode::WithMicrophone => ForegroundMicUsage::CameraAndMicrophone,
            AudioGuardMode::CameraOnly => ForegroundMicUsage::CameraOnly,
        };
        let _ = self.recorder.start_foreground_service(mic);
        let _ = self.commands.keep_screen_on(ScreenWake::KeepOn);
        self.haptics.set_recording_mode(HapticRecordingMode::RecordingActive);
    }

    fn end_recording_guard(&self) {
        self.haptics.set_recording_mode(HapticRecordingMode::Normal);
        let _ = self.commands.keep_screen_on(ScreenWake::AllowSleep);
        let _ = self.recorder.stop_foreground_service();
    }
}

/// Адаптер [`VideoRecorderService`] к нейтральному порту [`VideoEncoderPort`] из `video-output`.
pub struct ShellVideoEncoderPort {
    service: Arc<dyn VideoRecorderService>,
    override_target: Arc<Mutex<Option<VideoOutputTarget>>>,
}

impl ShellVideoEncoderPort {
    pub fn new(service: Arc<dyn VideoRecorderService>) -> Self {
        Self {
            service,
            override_target: Arc::new(Mutex::new(None)),
        }
    }

    /// Переопределяет цель файла для следующей записи (например, прямой `.mp4` в сценарии матрицы).
    pub fn set_next_target_override(&self, target: Option<VideoOutputTarget>) {
        *self.override_target.lock().unwrap_or_else(PoisonError::into_inner) = target;
    }

    fn default_target_for(destination: &StorageDestination) -> VideoOutputTarget {
        match destination {
            StorageDestination::DefaultMediaStore => VideoOutputTarget::MediaStore {
                display_name: default_video_display_name(),
                relative_path: "DCIM/Camera".to_owned(),
            },
            StorageDestination::CustomSafFolder(uri) | StorageDestination::UsbOtgSaf(uri) => {
                VideoOutputTarget::FilePath {
                    path: uri.as_str().to_owned(),
                }
            }
        }
    }

    fn target_for(&self, destination: &StorageDestination) -> VideoOutputTarget {
        let overridden = self
            .override_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        overridden.unwrap_or_else(|| Self::default_target_for(destination))
    }
}

impl VideoEncoderPort for ShellVideoEncoderPort {
    fn available_space_bytes(&self, destination: &StorageDestination) -> Result<u64, StoragePortError> {
        let target = self.target_for(destination);
        self.service.available_space_bytes(&target).map_err(|err| match err {
            VideoRecorderFailure::StorageFull { .. } => StoragePortError::Unavailable {
                reason: err.to_string(),
            },
            other => StoragePortError::Unavailable {
                reason: other.to_string(),
            },
        })
    }

    fn open(&self, request: &VideoSessionOpenRequest) -> Result<Box<dyn ActiveVideoEncoder>, VideoEncoderPortError> {
        // Замок `override_target` отпускается на `;` до вызова `default_target_for`.
        let overridden = self
            .override_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let target = overridden.unwrap_or_else(|| Self::default_target_for(&request.destination));
        let (width, height) = request.resolution.dimensions();
        let codec = match request.codec {
            VideoCodec::H264 => VideoCodecKind::H264,
            VideoCodec::Hevc => VideoCodecKind::Hevc,
        };
        let color = match request.color {
            VideoColorProfile::Sdr8Rec709 => VideoRecorderColor::Sdr8Bt709,
            VideoColorProfile::Hdr10Hlg => VideoRecorderColor::Hdr10Hlg,
            VideoColorProfile::Hdr10Pq => VideoRecorderColor::Hdr10Pq {
                nominal_peak_nits: DEFAULT_HDR_PEAK_NITS,
            },
            VideoColorProfile::LogAcescct => VideoRecorderColor::LogAcescct,
        };
        let audio = if !request.records_audio {
            VideoAudioTrackSpec::Disabled
        } else {
            let bitrate_bps = match request.audio.format {
                AudioFormat::Aac { bitrate_kbps } => bitrate_kbps.as_bps(),
                AudioFormat::WavLpcm { .. } => 256_000,
            };
            let channel_count = match request.audio.dsp.channels {
                AudioChannelLayout::Mono => 1,
                AudioChannelLayout::Stereo => 2,
            };
            VideoAudioTrackSpec::Aac {
                sample_rate_hz: 48_000,
                channel_count,
                bitrate_bps,
                initial_mute_ms: AUDIO_START_MUTE_MS,
            }
        };
        let spec = VideoRecorderSpec {
            target,
            width,
            height,
            fps: request.output_fps.as_u32(),
            bitrate_bps: request.bitrate_bps,
            i_frame_interval_s: request.i_frame_interval_s,
            orientation_hint_degrees: request.orientation_hint_degrees,
            codec,
            color,
            audio,
        };
        let session = self
            .service
            .open(&spec)
            .map_err(|err| VideoEncoderPortError::StartFailed {
                reason: err.to_string(),
            })?;
        Ok(Box::new(ShellActiveEncoder(session)))
    }
}

struct ShellActiveEncoder(Box<dyn VideoRecorderSession>);

impl ActiveVideoEncoder for ShellActiveEncoder {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.0.take_input_surface()
    }

    fn set_paused(&mut self, state: EncoderPauseState) {
        let update = match state {
            EncoderPauseState::Paused => VideoPauseUpdate::Paused,
            EncoderPauseState::Recording { total_paused_offset_ns } => VideoPauseUpdate::Resumed {
                total_paused_offset_us: total_paused_offset_ns / 1_000,
            },
        };
        let _ = self.0.set_paused(update);
    }

    fn poll_health(&self) -> EncoderHealth {
        match self.0.poll_state() {
            VideoRecorderRuntimeState::Running | VideoRecorderRuntimeState::Paused => EncoderHealth::Running,
            VideoRecorderRuntimeState::Failed(err) => EncoderHealth::Failed {
                detail: err.to_string(),
            },
        }
    }

    fn finish(self: Box<Self>, timeout: Duration) -> Result<video_output::EncoderFinishStats, VideoEncoderPortError> {
        let stats = self
            .0
            .finish(timeout)
            .map_err(|err| VideoEncoderPortError::FinalizeFailed {
                reason: err.to_string(),
            })?;
        Ok(video_output::EncoderFinishStats {
            media_uri: stats.media_uri,
            file_path: stats.file_path,
            file_size_bytes: stats.file_size_bytes,
            encoded_video_frames: stats.encoded_video_frames,
            encoded_audio_frames: stats.encoded_audio_frames,
            container_finalized: stats.reached_eos && stats.file_size_bytes > 0,
        })
    }

    fn abort(self: Box<Self>) {
        self.0.abort();
    }
}

/// Итог остановки записи через [`ProductVideoRecorder`].
#[derive(Debug, Clone, PartialEq)]
pub enum VideoStopOutcome {
    Saved(SavedRecording),
    SavedWithReason {
        saved: SavedRecording,
        reason: VideoStopReason,
    },
    Failed(VideoStopReason),
}

/// Оркестратор продуктовой записи видео в `fasticamera-app`.
pub struct ProductVideoRecorder {
    encoder_port: Arc<ShellVideoEncoderPort>,
    coordinator: VideoRecordingCoordinator,
    render: Arc<dyn RenderControl>,
    camera: Option<CameraHandle>,
    shutter_sound: Arc<dyn ShutterSoundService>,
    still_services: Option<VideoStillPlatformServices>,
    interrupt_signal: VideoInterruptSignal,
    active_extent: Option<(u32, u32)>,
    active_orientation_degrees: u32,
}

impl ProductVideoRecorder {
    pub fn new(
        recorder_service: Arc<dyn VideoRecorderService>,
        commands: Arc<dyn ShellCommands>,
        haptics: Arc<dyn HapticsService>,
        shutter_sound: Arc<dyn ShutterSoundService>,
        render: Arc<dyn RenderControl>,
        clock: Arc<dyn ClockPort>,
    ) -> Self {
        let encoder_port = Arc::new(ShellVideoEncoderPort::new(Arc::clone(&recorder_service)));
        let guard = Arc::new(ShellLifecycleGuard::new(recorder_service, commands, haptics));
        let coordinator =
            VideoRecordingCoordinator::new(Arc::clone(&encoder_port) as Arc<dyn VideoEncoderPort>, clock, guard);
        Self {
            encoder_port,
            coordinator,
            render,
            camera: None,
            shutter_sound,
            still_services: None,
            interrupt_signal: VideoInterruptSignal::new(),
            active_extent: None,
            active_orientation_degrees: 0,
        }
    }

    #[must_use]
    pub fn with_camera(mut self, camera: CameraHandle) -> Self {
        self.camera = Some(camera);
        self
    }

    #[must_use]
    pub fn with_still_services(mut self, services: VideoStillPlatformServices) -> Self {
        self.still_services = Some(services);
        self
    }

    #[must_use]
    pub fn with_interrupt_signal(mut self, signal: VideoInterruptSignal) -> Self {
        self.interrupt_signal = signal;
        self
    }

    pub fn interrupt_signal(&self) -> VideoInterruptSignal {
        self.interrupt_signal.clone()
    }

    pub fn recording_state(&self) -> RecordingState {
        self.coordinator.recording_state()
    }

    pub fn space_status(&self) -> SpaceStatus {
        self.coordinator.space_status()
    }

    pub fn telemetry(&self) -> VideoRecordingTelemetry {
        self.coordinator.telemetry()
    }

    /// Сбрасывает завершённое состояние в `Idle` перед следующей записью.
    pub fn reset_to_idle(&mut self) -> Result<(), CoordinatorError> {
        self.coordinator.reset_to_idle()
    }

    /// Запускает запись: звук старта (с учётом silent-режима), `Torch Auto` (A3), место (A4), кодер и `Attach`.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        profile: &ResolvedVideoProfile,
        destination: StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        orientation_hint_degrees: u16,
        audio_config: AudioRecordingConfig,
        chain_mode: VideoProbeChainMode,
        target_override: Option<VideoOutputTarget>,
    ) -> Result<(), String> {
        self.interrupt_signal.clear();
        let _ = self.shutter_sound.play_video_start_sound();
        if let Some(camera) = &self.camera {
            let _ = camera.set_video_recording_activity(VideoRecordingActivity::Active);
        }

        self.encoder_port.set_next_target_override(target_override);
        let surface = match self.coordinator.start(
            profile,
            destination,
            warning_threshold,
            orientation_hint_degrees,
            audio_config,
        ) {
            Ok(surface) => surface,
            Err(err) => {
                if let Some(camera) = &self.camera {
                    let _ = camera.set_video_recording_activity(VideoRecordingActivity::Inactive);
                }
                return Err(err.to_string());
            }
        };

        let (width, height) = profile.resolution.dimensions();
        let color_mode = match profile.color {
            VideoColorProfile::Sdr8Rec709 => VideoProbeColorMode::Sdr8,
            VideoColorProfile::Hdr10Hlg => VideoProbeColorMode::Hlg10,
            VideoColorProfile::Hdr10Pq => VideoProbeColorMode::Pq10 {
                nominal_peak_nits: DEFAULT_HDR_PEAK_NITS,
            },
            VideoColorProfile::LogAcescct => VideoProbeColorMode::LogAcescct10,
        };
        let delivery = self
            .render
            .video_probe(VideoProbeCommand::Attach(VideoProbeAttachRequest {
                surface,
                extent: render_loop::viewfinder::VideoProbeTargetExtent { width, height },
                color_mode,
                fps: profile.capture_fps.as_u32(),
                chain_mode,
                stab_margin_cells: (0, 0),
            }));
        if !matches!(delivery, ControlDelivery::Delivered) {
            let _ = self.coordinator.finalize_after_render_detach(
                VideoStopReason::CameraStreamError {
                    detail: format!("поток рендера не принял поверхность кодера: {delivery:?}"),
                },
                Duration::from_secs(2),
            );
            if let Some(camera) = &self.camera {
                let _ = camera.set_video_recording_activity(VideoRecordingActivity::Inactive);
            }
            return Err(format!("не удалось подключить кодер к потоку рендера: {delivery:?}"));
        }
        self.active_extent = Some((width, height));
        self.active_orientation_degrees = u32::from(orientation_hint_degrees);
        Ok(())
    }

    /// Ставит запись на паузу и отключает отправку кадров в swapchain кодера.
    pub fn pause(&mut self) -> Result<PauseOutcome, String> {
        let outcome = self.coordinator.pause().map_err(|err| err.to_string())?;
        let delivery = self.render.video_probe(VideoProbeCommand::Pause);
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда Pause не доставлена рендеру: {delivery:?}"));
        }
        Ok(outcome)
    }

    /// Возобновляет запись со сдвигом таймштампов `CLOCK_BOOTTIME` на суммарную паузу.
    pub fn resume(&mut self) -> Result<PauseOutcome, String> {
        let outcome = self.coordinator.resume().map_err(|err| err.to_string())?;
        let paused_offset_ns = match outcome.render {
            video_output::RenderPauseDirective::Resume { paused_offset_ns } => paused_offset_ns,
            video_output::RenderPauseDirective::Pause => 0,
        };
        let delivery = self.render.video_probe(VideoProbeCommand::Resume { paused_offset_ns });
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда Resume не доставлена рендерам: {delivery:?}"));
        }
        Ok(outcome)
    }

    /// Переключает экранный `View Assist` на лету без второго прохода ISP и без перезапуска кодера.
    pub fn set_view_assist(&self, mode: ViewAssistMode) -> Result<(), String> {
        let render_mode = match mode {
            ViewAssistMode::FlatLog => VideoViewAssistMode::FlatLog,
            ViewAssistMode::Rec709Preview => VideoViewAssistMode::Rec709Preview,
        };
        let delivery = self.render.video_probe(VideoProbeCommand::SetViewAssist(render_mode));
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда SetViewAssist не доставлена рендеру: {delivery:?}"));
        }
        Ok(())
    }

    /// Запускает неблокирующее фото во время записи видео (`VD19` / A1).
    pub fn trigger_video_still(
        &self,
        format: VideoStillFormatChoice,
    ) -> Result<std::sync::mpsc::Receiver<Result<VideoStillCaptureOutcome, String>>, String> {
        let Some(services) = &self.still_services else {
            return Err("сервисы сохранения видеофото не подключены".to_owned());
        };
        let Some((width, height)) = self.active_extent else {
            return Err("видеозапись неактивна".to_owned());
        };
        start_video_still(
            services,
            &self.render,
            format,
            width,
            height,
            self.active_orientation_degrees,
        )
    }

    /// Периодический опрос состояния рендера, прерываний (`A2`), здоровья кодера, места (`A4`) и тепла (`VD2`).
    pub fn poll_tick(&mut self, thermal: ThermalStatus, render_status: Option<&RenderStatus>) -> CoordinatorAction {
        if let Some(status) = render_status
            && let Some(vf) = status.backend.viewfinder.as_ref()
        {
            self.coordinator.note_render_stats(
                vf.video_probe.frames_composed,
                vf.video_probe.drops_camera_lost,
                vf.video_probe.drops_encoder_busy,
                0,
            );
        }
        if let Some(interrupt_reason) = self.interrupt_signal.take() {
            return CoordinatorAction::NeedFinalize(interrupt_reason);
        }
        self.coordinator.poll_tick(thermal)
    }

    /// Штатно или аварийно отцепляет рендер, финализирует `.mp4` (`moov`), снимает guard и играет звук стопа.
    pub fn stop_and_finalize(
        &mut self,
        reason: VideoStopReason,
        render_status_source: &dyn RenderStatusSource,
        timeout: Duration,
    ) -> Result<VideoStopOutcome, String> {
        let cmds_before = count_render_video_cmds(render_status_source);
        if matches!(
            self.render.video_probe(VideoProbeCommand::Detach),
            ControlDelivery::Delivered
        ) {
            wait_for_render_detach(render_status_source, cmds_before, RENDER_DETACH_TIMEOUT);
        }
        self.active_extent = None;
        if let Some(camera) = &self.camera {
            let _ = camera.set_video_recording_activity(VideoRecordingActivity::Inactive);
        }

        let phase = self
            .coordinator
            .finalize_after_render_detach(reason, timeout)
            .map_err(|err| err.to_string())?
            .clone();

        // Звук остановки играется СТРОГО ПОСЛЕ закрытия аудио/видео муксера, чтобы никогда не попасть в файл.
        let outcome = match phase {
            CoordinatorPhase::Saved(saved) => {
                let _ = self.shutter_sound.play_video_stop_sound();
                VideoStopOutcome::Saved(saved)
            }
            CoordinatorPhase::SavedWithReason { saved, reason } => {
                let _ = self.shutter_sound.play_video_stop_sound();
                VideoStopOutcome::SavedWithReason { saved, reason }
            }
            CoordinatorPhase::Failed(reason) => VideoStopOutcome::Failed(reason),
            other => VideoStopOutcome::Failed(VideoStopReason::EncoderOrMuxerError {
                detail: format!("неожиданная фаза после финализации: {other:?}"),
            }),
        };
        Ok(outcome)
    }
}

fn count_render_video_cmds(source: &dyn RenderStatusSource) -> u64 {
    match source.observe() {
        RenderObservation::Live { status, .. } => {
            let log = &status.video_probe_commands;
            log.applied + log.already_attached + log.nothing_to_detach + log.rejected + log.unsupported
        }
        RenderObservation::Unavailable { .. } => 0,
    }
}

fn wait_for_render_detach(source: &dyn RenderStatusSource, cmd_before: u64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if count_render_video_cmds(source) > cmd_before {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn default_video_display_name() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("VID_{millis}.mp4")
}
