//! Сценарии приёмки сессии 02 (`video-record-*`): продуктовый кодер видео, пауза/фото, прерывание, звук/хаптика.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use camera_contract::stream::{StreamMode, TargetFrameRate};
use render_loop::viewfinder::VideoProbeChainMode;
use serde::Serialize;
use shell_contract::commands::CommandOutcome;
use shell_contract::haptics::{HapticOutcome, HapticPattern};
use shell_contract::permission::AudioPermission;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, ResolvedVideoProfile, StorageDestination, VideoCodec,
    VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    resolve_video_profile,
};
use video_output::CoordinatorAction;

use super::detail::emit_details;
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::viewfinder_session::{SessionTick, SessionTiming, ViewfinderSession};
use crate::camera_presentation::CameraPresentation;
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::gpu_services::{RenderObservation, ValidationState};
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::video_recording::{ProductVideoRecorder, VideoStillCaptureOutcome, VideoStillFormatChoice};

const AUDIO_PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const CODEC_FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const MATRIX_CLIP_MS: u64 = 1_800;
const PAUSE_STILL_SEGMENT_MS: u64 = 2_500;
const PAUSE_HOLD_MS: u64 = 2_000;
const INTERRUPT_RECORD_MS: u64 = 2_000;
const SOUND_RECORD_MS: u64 = 1_500;

const MATRIX_DIR: &str = "video_matrix";
const PAUSE_STILL_PATH: &str = "video_s02_pause_still.mp4";
const INTERRUPT_PATH: &str = "video_s02_interrupt.mp4";
const SOUND_CHECK_PATH: &str = "video_s02_sound_check.mp4";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoRecordCoreKind {
    Matrix,
    PauseStill,
    Interrupt,
    SoundCheck,
}

pub struct VideoRecordCoreScenario {
    kind: VideoRecordCoreKind,
    run: Option<CoreRun>,
}

impl VideoRecordCoreScenario {
    pub fn new(kind: VideoRecordCoreKind) -> Self {
        Self { kind, run: None }
    }
}

#[derive(Clone)]
struct ComboJob {
    label: String,
    profile: ResolvedVideoProfile,
    output_path: String,
    capture_fps: VideoFps,
}

#[derive(Debug, Clone, Serialize)]
struct ComboReportEntry {
    label: String,
    width: u32,
    height: u32,
    fps: u32,
    codec: String,
    color: String,
    encoded_video_frames: u64,
    camera_lost_frames: u64,
    encoder_busy_drops: u64,
    cpu_video_frame_copies: u64,
    file_size_bytes: u64,
    file_path: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct CoreReport {
    kind: &'static str,
    combos_total: usize,
    combos_passed: usize,
    combos_failed: usize,
    #[serde(skip_serializing)]
    combos: Vec<ComboReportEntry>,
    heif_still_uri: Option<String>,
    heif_still_dimensions: Option<(u32, u32)>,
    jpeg_still_uri: Option<String>,
    jpeg_still_dimensions: Option<(u32, u32)>,
    recorded_duration_us: u64,
    encoded_video_frames: u64,
    camera_lost_frames: u64,
    encoder_busy_drops: u64,
    cpu_video_frame_copies: u64,
    file_size_bytes: u64,
    file_path: Option<String>,
    haptic_during_recording: Option<HapticOutcome>,
    haptic_after_stop: Option<HapticOutcome>,
    interrupt_stop_reason: Option<VideoStopReason>,
    validation_state: Option<ValidationState>,
    validation_errors: u64,
    validation_warnings: u64,
    violations: Vec<String>,
}

struct StillHandles {
    heif_rx: Option<mpsc::Receiver<Result<VideoStillCaptureOutcome, String>>>,
    jpeg_rx: Option<mpsc::Receiver<Result<VideoStillCaptureOutcome, String>>>,
}

enum Phase {
    WaitingAudioPermission { deadline: Deadline },
    PreparingViewfinder,
    RecordingSegment1 { until: Deadline, still_taken: bool },
    PausedSegment { until: Deadline },
    RecordingSegment2 { until: Deadline, still_taken: bool },
}

struct CoreRun {
    kind: VideoRecordCoreKind,
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<ComboJob>,
    current_job_idx: usize,
    active_fps: Option<VideoFps>,
    phase: Phase,
    stills: StillHandles,
    last_presentation: Option<Box<CameraPresentation>>,
    report: CoreReport,
    finished: bool,
}

impl ObservingScenario for VideoRecordCoreScenario {
    fn name(&self) -> &'static str {
        match self.kind {
            VideoRecordCoreKind::Matrix => "video-record-matrix",
            VideoRecordCoreKind::PauseStill => "video-record-pause-still",
            VideoRecordCoreKind::Interrupt => "video-record-interrupt",
            VideoRecordCoreKind::SoundCheck => "video-record-sound-check",
        }
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let camera = context.camera;
        let running = match camera.running() {
            Ok(r) => r,
            Err(unavailable) => return ScenarioStep::Finished(failed(unavailable.to_string())),
        };
        let Some(rec_service) = context.services.video_recorder.clone() else {
            return ScenarioStep::Finished(failed("VideoRecorderService не подключён в ShellServices"));
        };
        let Some(shutter_sound) = context.services.shutter_sound.clone() else {
            return ScenarioStep::Finished(failed("ShutterSoundService не подключён в ShellServices"));
        };
        let vf_config = camera.scenarios().viewfinder.clone();
        let vf_base_step = match vf_config.headroom_step() {
            Ok(step) => step,
            Err(err) => return ScenarioStep::Finished(failed(format!("headroom_step: {err}"))),
        };
        let vf_timing = SessionTiming::of(&vf_config);

        let mut recorder = ProductVideoRecorder::new(
            Arc::clone(&rec_service),
            Arc::clone(&context.services.haptics),
            shutter_sound,
            context.gpu.render_control(),
            Arc::clone(context.time),
        )
        .with_camera(running.handle().clone())
        // Журнал «чёрный ящик» (E16): запуск сценария с `-e flight_recorder on` снимает журнал без нажатий.
        .with_recording_journal(context.recording_journal())
        .with_video_pool_plan(camera.video_pool_plan())
        .with_audio_capture_without_system_muxer(context.services.audio_capture.clone());
        if let Some(still_services) = context.services.video_still.clone() {
            recorder = recorder.with_still_services(still_services);
        }

        let jobs = build_jobs(self.kind);
        let first_fps = jobs[0].capture_fps;

        let (viewfinder, phase) = if !rec_service.has_audio_permission() {
            match rec_service.request_audio_permission() {
                CommandOutcome::Queued => (
                    None,
                    Phase::WaitingAudioPermission {
                        deadline: Deadline::after_millis(
                            context.now,
                            u64::try_from(AUDIO_PERMISSION_TIMEOUT.as_millis()).unwrap_or(60_000),
                        ),
                    },
                ),
                other => {
                    return ScenarioStep::Finished(failed(format!("запрос RECORD_AUDIO отклонён: {other:?}")));
                }
            }
        } else {
            match start_vf_for_fps(context, running, &vf_base_step, vf_timing, first_fps) {
                Ok(session) => (Some(session), Phase::PreparingViewfinder),
                Err(msg) => return ScenarioStep::Finished(failed(msg)),
            }
        };

        self.run = Some(CoreRun {
            kind: self.kind,
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs,
            current_job_idx: 0,
            active_fps: if matches!(phase, Phase::PreparingViewfinder) {
                Some(first_fps)
            } else {
                None
            },
            phase,
            stills: StillHandles {
                heif_rx: None,
                jpeg_rx: None,
            },
            last_presentation: None,
            report: CoreReport {
                kind: self.name(),
                ..CoreReport::default()
            },
            finished: false,
        });
        context.emit_stage("started", stage_fields([("kind", self.name().into())]));
        ScenarioStep::Continue
    }

    fn on_event(&mut self, event: ObservedEvent, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        if event.audio_permission == Some(AudioPermission::Granted)
            && matches!(run.phase, Phase::WaitingAudioPermission { .. })
            && let Ok(running) = context.camera.running()
        {
            let first_fps = run.jobs[0].capture_fps;
            match start_vf_for_fps(context, running, &run.vf_base_step, run.vf_timing, first_fps) {
                Ok(session) => {
                    run.viewfinder = Some(session);
                    run.active_fps = Some(first_fps);
                    run.phase = Phase::PreparingViewfinder;
                }
                Err(msg) => {
                    run.report.violations.push(msg);
                    return self.finish_now(context);
                }
            }
        }
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Ok(running) = context.camera.running() else {
            return ScenarioStep::Continue;
        };
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        if run.tick(context, running) {
            return self.finish_now(context);
        }
        ScenarioStep::Continue
    }
}

impl VideoRecordCoreScenario {
    fn finish_now(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(mut run) = self.run.take() else {
            return ScenarioStep::Finished(failed("потеряно состояние сценария"));
        };
        if !run.finished {
            let _ = run.recorder.stop_and_finalize(
                VideoStopReason::UserStopped,
                &*context.gpu.render,
                CODEC_FINISH_TIMEOUT,
            );
        }
        let mut report = run.report;
        if let RenderObservation::Live { status, validation } = context.gpu.render.observe() {
            report.validation_state = Some(validation);
            report.validation_errors = status.backend.validation_errors;
            report.validation_warnings = status.backend.validation_warnings;
            if status.backend.validation_errors > 0 || status.backend.validation_warnings > 0 {
                report.violations.push(format!(
                    "VVL: errors={}, warnings={}",
                    status.backend.validation_errors, status.backend.validation_warnings
                ));
            }
        }
        let combos = std::mem::take(&mut report.combos);
        report.combos_total = combos.len();
        report.combos_passed = combos.iter().filter(|entry| entry.error.is_none()).count();
        report.combos_failed = combos.len() - report.combos_passed;
        if !combos.is_empty() {
            let items = combos
                .into_iter()
                .filter_map(|entry| serde_json::to_value(entry).ok())
                .collect();
            emit_details(context, "detail_matrix_combos", items);
        }
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl CoreRun {
    fn tick(&mut self, context: &mut ScenarioContext<'_>, running: &RunningCamera) -> bool {
        if let Phase::WaitingAudioPermission { deadline } = self.phase {
            if deadline.is_expired(context.now) {
                self.report.violations.push("таймаут ожидания RECORD_AUDIO".to_owned());
                return true;
            }
            return false;
        }

        let Some(viewfinder) = self.viewfinder.as_mut() else {
            return false;
        };
        let pres = match viewfinder.tick(context, running) {
            SessionTick::Preparing => return false,
            SessionTick::Failed(err) => {
                self.report.violations.push(err.describe());
                return true;
            }
            SessionTick::BecameLive(p) | SessionTick::Live(p) => p,
        };
        self.last_presentation = Some(pres);

        let thermal = context
            .thermal_policy
            .latest_reading()
            .map(|reading| reading.status)
            .unwrap_or(ThermalStatus::None);
        let render_obs = match context.gpu.render.observe() {
            crate::gpu_services::RenderObservation::Live { status, .. } => Some(status),
            crate::gpu_services::RenderObservation::Unavailable { .. } => None,
        };
        if let CoordinatorAction::NeedFinalize(reason) = self.recorder.poll_tick(thermal, render_obs.as_deref()) {
            self.finish_current_job(context, reason.clone());
            if self.kind == VideoRecordCoreKind::Interrupt {
                self.report.interrupt_stop_reason = Some(reason);
                self.finished = true;
                return true;
            }
        }

        match self.phase {
            Phase::WaitingAudioPermission { .. } => false,
            Phase::PreparingViewfinder => self.begin_current_job(context),
            Phase::RecordingSegment1 { until, still_taken } => {
                if self.kind == VideoRecordCoreKind::PauseStill && !still_taken {
                    if let Ok(rx) = self.recorder.trigger_video_still(VideoStillFormatChoice::Heif) {
                        self.stills.heif_rx = Some(rx);
                    } else {
                        self.report
                            .violations
                            .push("не удалось запустить HEIF видеофото".to_owned());
                    }
                    self.phase = Phase::RecordingSegment1 {
                        until,
                        still_taken: true,
                    };
                    return false;
                }
                if !until.is_expired(context.now) {
                    return false;
                }
                match self.kind {
                    VideoRecordCoreKind::Matrix => {
                        self.finish_current_job(context, VideoStopReason::UserStopped);
                        self.advance_matrix_or_done(context, running)
                    }
                    VideoRecordCoreKind::PauseStill => {
                        if let Err(err) = self.recorder.pause() {
                            self.report.violations.push(format!("Pause: {err}"));
                            return true;
                        }
                        self.phase = Phase::PausedSegment {
                            until: Deadline::after_millis(context.now, PAUSE_HOLD_MS),
                        };
                        false
                    }
                    VideoRecordCoreKind::Interrupt => {
                        self.recorder
                            .interrupt_signal()
                            .request_stop(VideoStopReason::LifecycleInterrupted);
                        false
                    }
                    VideoRecordCoreKind::SoundCheck => {
                        self.report.haptic_during_recording =
                            Some(context.services.haptics.play(HapticPattern::SelectionTick));
                        self.finish_current_job(context, VideoStopReason::UserStopped);
                        self.report.haptic_after_stop =
                            Some(context.services.haptics.play(HapticPattern::SelectionTick));
                        if self.report.haptic_during_recording != Some(HapticOutcome::SuppressedByRecording) {
                            self.report.violations.push(format!(
                                "хаптика во время записи не подавлена: {:?}",
                                self.report.haptic_during_recording
                            ));
                        }
                        if matches!(
                            self.report.haptic_after_stop,
                            Some(HapticOutcome::SuppressedByRecording)
                        ) {
                            self.report
                                .violations
                                .push("хаптика осталась подавлена после окончания записи".to_owned());
                        }
                        self.finished = true;
                        true
                    }
                }
            }
            Phase::PausedSegment { until } => {
                if !until.is_expired(context.now) {
                    return false;
                }
                if let Err(err) = self.recorder.resume() {
                    self.report.violations.push(format!("Resume: {err}"));
                    return true;
                }
                self.phase = Phase::RecordingSegment2 {
                    until: Deadline::after_millis(context.now, PAUSE_STILL_SEGMENT_MS),
                    still_taken: false,
                };
                false
            }
            Phase::RecordingSegment2 { until, still_taken } => {
                if !still_taken {
                    if let Ok(rx) = self.recorder.trigger_video_still(VideoStillFormatChoice::Jpeg) {
                        self.stills.jpeg_rx = Some(rx);
                    } else {
                        self.report
                            .violations
                            .push("не удалось запустить JPEG видеофото".to_owned());
                    }
                    self.phase = Phase::RecordingSegment2 {
                        until,
                        still_taken: true,
                    };
                    return false;
                }
                if !until.is_expired(context.now) {
                    return false;
                }
                self.finish_current_job(context, VideoStopReason::UserStopped);
                self.collect_stills();
                self.finished = true;
                true
            }
        }
    }

    fn begin_current_job(&mut self, context: &mut ScenarioContext<'_>) -> bool {
        let job = self.jobs[self.current_job_idx].clone();
        if let Err(err) = self.recorder.reset_to_idle() {
            self.report.violations.push(format!("reset_to_idle: {err}"));
            return true;
        }
        let target_override = Some(VideoOutputTarget::FilePath {
            path: job.output_path.clone(),
        });
        if let Err(err) = self.recorder.start(
            &job.profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            target_override,
        ) {
            let msg = format!("{}: старт: {err}", job.label);
            if self.kind == VideoRecordCoreKind::Matrix {
                let (w, h) = job.profile.resolution.dimensions();
                self.report.combos.push(ComboReportEntry {
                    label: job.label.clone(),
                    width: w,
                    height: h,
                    fps: job.profile.output_fps.as_u32(),
                    codec: format!("{:?}", job.profile.codec),
                    color: format!("{:?}", job.profile.color),
                    encoded_video_frames: 0,
                    camera_lost_frames: 0,
                    encoder_busy_drops: 0,
                    cpu_video_frame_copies: 0,
                    file_size_bytes: 0,
                    file_path: job.output_path.clone(),
                    error: Some(msg.clone()),
                });
            }
            self.report.violations.push(msg);
            return true;
        }
        context.emit_stage(
            "recording_job_started",
            stage_fields([("job", job.label.clone().into())]),
        );
        let duration_ms = match self.kind {
            VideoRecordCoreKind::Matrix => MATRIX_CLIP_MS,
            VideoRecordCoreKind::PauseStill => PAUSE_STILL_SEGMENT_MS,
            VideoRecordCoreKind::Interrupt => INTERRUPT_RECORD_MS,
            VideoRecordCoreKind::SoundCheck => SOUND_RECORD_MS,
        };
        self.phase = Phase::RecordingSegment1 {
            until: Deadline::after_millis(context.now, duration_ms),
            still_taken: false,
        };
        false
    }

    fn finish_current_job(&mut self, context: &mut ScenarioContext<'_>, reason: VideoStopReason) {
        let job = &self.jobs[self.current_job_idx];
        let (w, h) = job.profile.resolution.dimensions();
        match self
            .recorder
            .stop_and_finalize(reason.clone(), &*context.gpu.render, CODEC_FINISH_TIMEOUT)
        {
            Ok(outcome) => {
                let (saved, err_text) = match outcome {
                    crate::video_recording::VideoStopOutcome::Saved(s) => (Some(s), None),
                    crate::video_recording::VideoStopOutcome::SavedWithReason { saved, .. } => (Some(saved), None),
                    crate::video_recording::VideoStopOutcome::Failed(why) => (None, Some(format!("{why:?}"))),
                };
                if let Some(saved) = saved {
                    self.report.recorded_duration_us = saved.telemetry.recorded_duration_us;
                    self.report.encoded_video_frames = saved.telemetry.encoded_video_frames;
                    self.report.camera_lost_frames = saved.telemetry.camera_lost_frames;
                    self.report.encoder_busy_drops = saved.telemetry.encoder_busy_drops;
                    self.report.cpu_video_frame_copies = saved.telemetry.cpu_video_frame_copies;
                    self.report.file_size_bytes = saved.telemetry.bytes_written;
                    self.report.file_path = saved.file_path.clone();
                    if !saved.telemetry.is_zero_copy_clean() {
                        self.report
                            .violations
                            .push(format!("{}: cpu_video_frame_copies != 0", job.label));
                    }
                    if saved.telemetry.bytes_written == 0 || saved.telemetry.encoded_video_frames == 0 {
                        self.report.violations.push(format!("{}: пустой видеофайл", job.label));
                    }
                    if self.kind == VideoRecordCoreKind::Matrix {
                        self.report.combos.push(ComboReportEntry {
                            label: job.label.clone(),
                            width: w,
                            height: h,
                            fps: job.profile.output_fps.as_u32(),
                            codec: format!("{:?}", job.profile.codec),
                            color: format!("{:?}", job.profile.color),
                            encoded_video_frames: saved.telemetry.encoded_video_frames,
                            camera_lost_frames: saved.telemetry.camera_lost_frames,
                            encoder_busy_drops: saved.telemetry.encoder_busy_drops,
                            cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
                            file_size_bytes: saved.telemetry.bytes_written,
                            file_path: saved.file_path.unwrap_or_else(|| job.output_path.clone()),
                            error: None,
                        });
                    }
                } else if let Some(why) = err_text {
                    let msg = format!("{}: {why}", job.label);
                    self.report.violations.push(msg.clone());
                    if self.kind == VideoRecordCoreKind::Matrix {
                        self.report.combos.push(ComboReportEntry {
                            label: job.label.clone(),
                            width: w,
                            height: h,
                            fps: job.profile.output_fps.as_u32(),
                            codec: format!("{:?}", job.profile.codec),
                            color: format!("{:?}", job.profile.color),
                            encoded_video_frames: 0,
                            camera_lost_frames: 0,
                            encoder_busy_drops: 0,
                            cpu_video_frame_copies: 0,
                            file_size_bytes: 0,
                            file_path: job.output_path.clone(),
                            error: Some(msg),
                        });
                    }
                }
            }
            Err(err) => {
                self.report.violations.push(format!("{}: finalize: {err}", job.label));
            }
        }
    }

    fn advance_matrix_or_done(&mut self, context: &mut ScenarioContext<'_>, running: &RunningCamera) -> bool {
        if self.current_job_idx + 1 >= self.jobs.len() {
            self.finished = true;
            return true;
        }
        self.current_job_idx += 1;
        let next_fps = self.jobs[self.current_job_idx].capture_fps;
        if Some(next_fps) != self.active_fps {
            match start_vf_for_fps(context, running, &self.vf_base_step, self.vf_timing, next_fps) {
                Ok(session) => {
                    self.viewfinder = Some(session);
                    self.active_fps = Some(next_fps);
                }
                Err(msg) => {
                    self.report.violations.push(msg);
                    return true;
                }
            }
        }
        self.phase = Phase::PreparingViewfinder;
        false
    }

    fn collect_stills(&mut self) {
        if let Some(rx) = self.stills.heif_rx.take() {
            // Сценарий идёт на участнике-маршрутизаторе: обычный сон остановил бы поток, который готовит фото.
            match shell_contract::turns::recv_timeout(&rx, Duration::from_secs(6)) {
                Ok(Ok(out)) => {
                    self.report.heif_still_uri = Some(out.uri);
                    self.report.heif_still_dimensions = Some((out.width, out.height));
                }
                Ok(Err(err)) => self.report.violations.push(format!("HEIF видеофото: {err}")),
                Err(err) => self.report.violations.push(format!("HEIF видеофото канал: {err}")),
            }
        }
        if let Some(rx) = self.stills.jpeg_rx.take() {
            // Сценарий идёт на участнике-маршрутизаторе: обычный сон остановил бы поток, который готовит фото.
            match shell_contract::turns::recv_timeout(&rx, Duration::from_secs(6)) {
                Ok(Ok(out)) => {
                    self.report.jpeg_still_uri = Some(out.uri);
                    self.report.jpeg_still_dimensions = Some((out.width, out.height));
                }
                Ok(Err(err)) => self.report.violations.push(format!("JPEG видеофото: {err}")),
                Err(err) => self.report.violations.push(format!("JPEG видеофото канал: {err}")),
            }
        }
    }
}

fn start_vf_for_fps(
    context: &ScenarioContext<'_>,
    running: &RunningCamera,
    base_step: &ResolvedStep,
    timing: SessionTiming,
    fps: VideoFps,
) -> Result<ViewfinderSession, String> {
    let mut step = base_step.clone();
    let rate = TargetFrameRate::new(fps.as_u32()).map_err(|err| err.to_string())?;
    step.mode = StreamMode {
        frame_rate: rate,
        ..base_step.mode
    };
    ViewfinderSession::start(context, running, &step, timing).map_err(|err| err.describe())
}

fn build_jobs(kind: VideoRecordCoreKind) -> Vec<ComboJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let make_job = |res: VideoResolution, fps: VideoFps, codec: VideoCodec, color: VideoColorProfile, path: String| {
        let req = VideoProfileRequest {
            resolution: res,
            fps,
            codec,
            color,
            ..VideoProfileRequest::default()
        };
        let profile = resolve_video_profile(&req, &limits);
        let res_tag = match res {
            VideoResolution::P720 => "720p",
            VideoResolution::P1080 => "1080p",
            VideoResolution::Uhd4K => "4k",
        };
        let codec_tag = match codec {
            VideoCodec::H264 => "h264",
            VideoCodec::Hevc => "hevc",
        };
        let color_tag = match color {
            VideoColorProfile::Sdr8Rec709 => "sdr8",
            VideoColorProfile::Hdr10Hlg => "hlg10",
            VideoColorProfile::Hdr10Pq => "pq10",
            VideoColorProfile::LogAcescct => "log10",
        };
        let label = format!("{codec_tag}_{color_tag}_{res_tag}_{}fps", fps.as_u32());
        ComboJob {
            label,
            profile,
            output_path: path,
            capture_fps: fps,
        }
    };

    match kind {
        VideoRecordCoreKind::Matrix => {
            let mut jobs = Vec::with_capacity(26);
            for fps in [VideoFps::Fps60, VideoFps::Fps50, VideoFps::Fps30, VideoFps::Fps24] {
                for res in VideoResolution::ALL {
                    for codec in VideoCodec::ALL {
                        let temp = make_job(res, fps, codec, VideoColorProfile::Sdr8Rec709, String::new());
                        let path = format!("{MATRIX_DIR}/{}.mp4", temp.label);
                        jobs.push(ComboJob {
                            output_path: path,
                            ..temp
                        });
                    }
                }
            }
            for fps in [VideoFps::Fps60, VideoFps::Fps30] {
                let temp = make_job(
                    VideoResolution::Uhd4K,
                    fps,
                    VideoCodec::Hevc,
                    VideoColorProfile::Hdr10Hlg,
                    String::new(),
                );
                let path = format!("{MATRIX_DIR}/{}.mp4", temp.label);
                jobs.push(ComboJob {
                    output_path: path,
                    ..temp
                });
            }
            jobs
        }
        VideoRecordCoreKind::PauseStill => vec![make_job(
            VideoResolution::Uhd4K,
            VideoFps::Fps30,
            VideoCodec::Hevc,
            VideoColorProfile::Sdr8Rec709,
            PAUSE_STILL_PATH.to_owned(),
        )],
        VideoRecordCoreKind::Interrupt => vec![make_job(
            VideoResolution::P1080,
            VideoFps::Fps30,
            VideoCodec::Hevc,
            VideoColorProfile::Sdr8Rec709,
            INTERRUPT_PATH.to_owned(),
        )],
        VideoRecordCoreKind::SoundCheck => vec![make_job(
            VideoResolution::P1080,
            VideoFps::Fps30,
            VideoCodec::Hevc,
            VideoColorProfile::Sdr8Rec709,
            SOUND_CHECK_PATH.to_owned(),
        )],
    }
}
