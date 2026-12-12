//! Сценарий приёмки сессии 03 (`video-color-profiles`):
//! последовательная запись `4K60` HEVC Main 10 в профилях `HLG10`, `PQ10` и `ACEScct10 LOG`
//! (включая живое переключение `View Assist`: `FlatLog` → `Rec709Preview` → `FlatLog` без второго
//! прохода ISP и без влияния на кодер).

use std::sync::Arc;
use std::time::Duration;

use camera_contract::stream::{StreamMode, TargetFrameRate};
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{VideoProbeChainMode, VideoViewAssistMode};
use serde::Serialize;
use shell_contract::commands::CommandOutcome;
use shell_contract::permission::AudioPermission;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, ResolvedVideoProfile, StorageDestination, VideoCodec,
    VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    ViewAssistMode, resolve_video_profile,
};
use video_output::CoordinatorAction;

use super::detail::emit_details;
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::viewfinder_session::{SessionTick, SessionTiming, ViewfinderSession};
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::gpu_services::{RenderObservation, ValidationState};
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::video_recording::{ProductVideoRecorder, SystemBoottimeClock};

const AUDIO_PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const CODEC_FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const WARMUP_TIMEOUT_MS: u64 = 8_000;
const CLIP_DURATION_MS: u64 = 1_800;
const OUTPUT_DIR: &str = "video_color_profiles";

pub struct VideoColorProfilesScenario {
    run: Option<ColorProfilesRun>,
}

impl Default for VideoColorProfilesScenario {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoColorProfilesScenario {
    pub fn new() -> Self {
        Self { run: None }
    }
}

#[derive(Clone)]
struct ColorClipJob {
    label: &'static str,
    profile: ResolvedVideoProfile,
    view_assist: ViewAssistMode,
    output_path: String,
}

#[derive(Debug, Clone, Serialize)]
struct ColorClipEntry {
    label: &'static str,
    color: String,
    view_assist: &'static str,
    encoded_video_frames: u64,
    camera_lost_frames: u64,
    encoder_busy_drops: u64,
    cpu_video_frame_copies: u64,
    file_size_bytes: u64,
    file_path: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct ColorProfilesReport {
    kind: &'static str,
    clips_total: usize,
    clips_passed: usize,
    clips_failed: usize,
    view_assist_verified: bool,
    cpu_video_frame_copies: u64,
    clips: Vec<ColorClipEntry>,
    validation_state: Option<ValidationState>,
    validation_errors: u64,
    validation_warnings: u64,
    violations: Vec<String>,
}

enum Phase {
    WaitingAudioPermission { deadline: Deadline },
    PreparingViewfinder,
    WaitingFirstFrame { baseline_composed: u64, timeout: Deadline },
    RecordingClip { until: Deadline, assist_checked: bool },
}

struct ColorProfilesRun {
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<ColorClipJob>,
    current_idx: usize,
    phase: Phase,
    report: ColorProfilesReport,
    finished: bool,
}

impl ObservingScenario for VideoColorProfilesScenario {
    fn name(&self) -> &'static str {
        "video-color-profiles"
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
        let recorder = ProductVideoRecorder::new(
            Arc::clone(&rec_service),
            Arc::clone(&context.services.commands),
            Arc::clone(&context.services.haptics),
            shutter_sound,
            context.gpu.render_control(),
            Arc::new(SystemBoottimeClock),
        )
        .with_camera(running.handle().clone())
        // Журнал «чёрный ящик» (E16): запуск сценария с `-e flight_recorder on` снимает журнал без нажатий.
        .with_recording_journal(crate::flight_recorder::scenario_recording_journal())
        .with_video_pool_plan(camera.video_pool_plan());

        let jobs = build_color_jobs();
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
            match start_vf_4k60(context, running, &vf_base_step, vf_timing) {
                Ok(session) => (Some(session), Phase::PreparingViewfinder),
                Err(msg) => return ScenarioStep::Finished(failed(msg)),
            }
        };

        self.run = Some(ColorProfilesRun {
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs,
            current_idx: 0,
            phase,
            report: ColorProfilesReport {
                kind: "video-color-profiles",
                ..ColorProfilesReport::default()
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
        if let Some(perm) = event.audio_permission
            && matches!(run.phase, Phase::WaitingAudioPermission { .. })
        {
            match perm {
                AudioPermission::Granted => {
                    let Ok(running) = context.camera.running() else {
                        run.report.violations.push("камера остановлена вне сценария".to_owned());
                        return self.finish_now(context);
                    };
                    match start_vf_4k60(context, running, &run.vf_base_step, run.vf_timing) {
                        Ok(session) => {
                            run.viewfinder = Some(session);
                            run.phase = Phase::PreparingViewfinder;
                        }
                        Err(msg) => {
                            run.report.violations.push(msg);
                            return self.finish_now(context);
                        }
                    }
                }
                AudioPermission::Denied | AudioPermission::DeniedPermanently | AudioPermission::Cancelled => {
                    run.report
                        .violations
                        .push(format!("разрешение RECORD_AUDIO не выдано: {perm:?}"));
                    return self.finish_now(context);
                }
            }
        }
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        if context.camera.running().is_err() {
            run.report.violations.push("камера остановлена вне сценария".to_owned());
            return self.finish_now(context);
        }
        if run.tick(context) {
            return self.finish_now(context);
        }
        ScenarioStep::Continue
    }
}

impl VideoColorProfilesScenario {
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
        let _ = run.recorder.set_view_assist(ViewAssistMode::FlatLog);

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
        report.clips_total = report.clips.len();
        report.clips_passed = report.clips.iter().filter(|entry| entry.error.is_none()).count();
        report.clips_failed = report.clips_total.saturating_sub(report.clips_passed);
        if !report.view_assist_verified {
            report
                .violations
                .push("диагностика не подтвердила живое переключение View Assist".to_owned());
        }
        let items: Vec<_> = report
            .clips
            .iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect();
        if !items.is_empty() {
            emit_details(context, "detail_color_profile_clips", items);
        }
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl ColorProfilesRun {
    fn tick(&mut self, context: &mut ScenarioContext<'_>) -> bool {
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
        let Ok(running) = context.camera.running() else {
            return true;
        };
        match viewfinder.tick(context, running) {
            SessionTick::Preparing => return false,
            SessionTick::Failed(err) => {
                self.report.violations.push(err.describe());
                return true;
            }
            SessionTick::BecameLive(_) | SessionTick::Live(_) => {}
        }

        let thermal = context
            .thermal_policy
            .latest_reading()
            .map(|reading| reading.status)
            .unwrap_or(ThermalStatus::None);
        let render_obs = match context.gpu.render.observe() {
            RenderObservation::Live { status, .. } => Some(status),
            RenderObservation::Unavailable { .. } => None,
        };
        if let Some(status) = &render_obs
            && let Some(vf) = status.backend.viewfinder.as_ref()
            && vf.video_probe.view_assist == VideoViewAssistMode::Rec709Preview
        {
            self.report.view_assist_verified = true;
        }
        if let CoordinatorAction::NeedFinalize(reason) = self.recorder.poll_tick(thermal, render_obs.as_deref()) {
            self.finish_current_job(context, reason);
            return self.advance_or_done();
        }

        match self.phase {
            Phase::WaitingAudioPermission { .. } => false,
            Phase::PreparingViewfinder => self.begin_current_job(context, render_obs.as_deref()),
            Phase::WaitingFirstFrame {
                baseline_composed,
                timeout,
            } => {
                let current_composed = render_obs
                    .as_ref()
                    .and_then(|s| s.backend.viewfinder.as_ref())
                    .map_or(baseline_composed, |vf| vf.video_probe.frames_composed);
                if current_composed > baseline_composed || timeout.is_expired(context.now) {
                    self.phase = Phase::RecordingClip {
                        until: Deadline::after_millis(context.now, CLIP_DURATION_MS),
                        assist_checked: false,
                    };
                }
                false
            }
            Phase::RecordingClip { until, assist_checked } => {
                if !assist_checked && self.jobs[self.current_idx].view_assist == ViewAssistMode::Rec709Preview {
                    if let Err(err) = self.recorder.set_view_assist(ViewAssistMode::Rec709Preview) {
                        self.report.violations.push(err);
                    }
                    self.phase = Phase::RecordingClip {
                        until,
                        assist_checked: true,
                    };
                    return false;
                }
                if !until.is_expired(context.now) {
                    return false;
                }
                self.finish_current_job(context, VideoStopReason::UserStopped);
                self.advance_or_done()
            }
        }
    }

    fn begin_current_job(&mut self, context: &mut ScenarioContext<'_>, render_obs: Option<&RenderStatus>) -> bool {
        let job = self.jobs[self.current_idx].clone();
        if let Err(err) = self.recorder.reset_to_idle() {
            self.report.violations.push(format!("reset_to_idle: {err}"));
            return true;
        }
        if let Err(err) = self.recorder.set_view_assist(ViewAssistMode::FlatLog) {
            self.report
                .violations
                .push(format!("{}: set_view_assist: {err}", job.label));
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
            self.report.clips.push(ColorClipEntry {
                label: job.label,
                color: format!("{:?}", job.profile.color),
                view_assist: view_assist_tag(job.view_assist),
                encoded_video_frames: 0,
                camera_lost_frames: 0,
                encoder_busy_drops: 0,
                cpu_video_frame_copies: 0,
                file_size_bytes: 0,
                file_path: job.output_path,
                error: Some(msg.clone()),
            });
            self.report.violations.push(msg);
            return true;
        }
        context.emit_stage("color_clip_started", stage_fields([("clip", job.label.into())]));
        let baseline_composed = render_obs
            .and_then(|s| s.backend.viewfinder.as_ref())
            .map_or(0, |vf| vf.video_probe.frames_composed);
        self.phase = Phase::WaitingFirstFrame {
            baseline_composed,
            timeout: Deadline::after_millis(context.now, WARMUP_TIMEOUT_MS),
        };
        false
    }

    fn finish_current_job(&mut self, context: &mut ScenarioContext<'_>, reason: VideoStopReason) {
        let job = &self.jobs[self.current_idx];
        let _ = self.recorder.set_view_assist(ViewAssistMode::FlatLog);
        match self
            .recorder
            .stop_and_finalize(reason, &*context.gpu.render, CODEC_FINISH_TIMEOUT)
        {
            Ok(outcome) => {
                let (saved, err_text) = match outcome {
                    crate::video_recording::VideoStopOutcome::Saved(s) => (Some(s), None),
                    crate::video_recording::VideoStopOutcome::SavedWithReason { saved, .. } => (Some(saved), None),
                    crate::video_recording::VideoStopOutcome::Failed(why) => (None, Some(format!("{why:?}"))),
                };
                if let Some(saved) = saved {
                    self.report.cpu_video_frame_copies += saved.telemetry.cpu_video_frame_copies;
                    let mut entry_err = None;
                    if !saved.telemetry.is_zero_copy_clean() {
                        let msg = format!("{}: cpu_video_frame_copies != 0", job.label);
                        self.report.violations.push(msg.clone());
                        entry_err = Some(msg);
                    }
                    if saved.telemetry.bytes_written == 0 || saved.telemetry.encoded_video_frames == 0 {
                        let msg = format!("{}: пустой видеофайл", job.label);
                        self.report.violations.push(msg.clone());
                        entry_err = Some(msg);
                    }
                    self.report.clips.push(ColorClipEntry {
                        label: job.label,
                        color: format!("{:?}", job.profile.color),
                        view_assist: view_assist_tag(job.view_assist),
                        encoded_video_frames: saved.telemetry.encoded_video_frames,
                        camera_lost_frames: saved.telemetry.camera_lost_frames,
                        encoder_busy_drops: saved.telemetry.encoder_busy_drops,
                        cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
                        file_size_bytes: saved.telemetry.bytes_written,
                        file_path: saved.file_path.unwrap_or_else(|| job.output_path.clone()),
                        error: entry_err,
                    });
                } else if let Some(why) = err_text {
                    let msg = format!("{}: {why}", job.label);
                    self.report.violations.push(msg.clone());
                    self.report.clips.push(ColorClipEntry {
                        label: job.label,
                        color: format!("{:?}", job.profile.color),
                        view_assist: view_assist_tag(job.view_assist),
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
            Err(err) => {
                self.report.violations.push(format!("{}: finalize: {err}", job.label));
            }
        }
    }

    fn advance_or_done(&mut self) -> bool {
        if self.current_idx + 1 >= self.jobs.len() {
            self.finished = true;
            return true;
        }
        self.current_idx += 1;
        self.phase = Phase::PreparingViewfinder;
        false
    }
}

fn view_assist_tag(mode: ViewAssistMode) -> &'static str {
    match mode {
        ViewAssistMode::FlatLog => "flat_log",
        ViewAssistMode::Rec709Preview => "rec709_preview",
    }
}

fn start_vf_4k60(
    context: &ScenarioContext<'_>,
    running: &RunningCamera,
    base_step: &ResolvedStep,
    timing: SessionTiming,
) -> Result<ViewfinderSession, String> {
    let mut step = base_step.clone();
    let rate = TargetFrameRate::new(60).map_err(|err| err.to_string())?;
    step.mode = StreamMode {
        frame_rate: rate,
        ..base_step.mode
    };
    ViewfinderSession::start(context, running, &step, timing).map_err(|err| err.describe())
}

fn build_color_jobs() -> Vec<ColorClipJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let make = |label: &'static str, color: VideoColorProfile, view_assist: ViewAssistMode| {
        let req = VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            codec: VideoCodec::Hevc,
            color,
            ..VideoProfileRequest::default()
        };
        ColorClipJob {
            label,
            profile: resolve_video_profile(&req, &limits),
            view_assist,
            output_path: format!("{OUTPUT_DIR}/{label}.mp4"),
        }
    };
    vec![
        make("hlg10_4k60", VideoColorProfile::Hdr10Hlg, ViewAssistMode::FlatLog),
        make("pq10_4k60", VideoColorProfile::Hdr10Pq, ViewAssistMode::FlatLog),
        make(
            "acescct10_flat_4k60",
            VideoColorProfile::LogAcescct,
            ViewAssistMode::FlatLog,
        ),
        make(
            "acescct10_assist_4k60",
            VideoColorProfile::LogAcescct,
            ViewAssistMode::Rec709Preview,
        ),
    ]
}
