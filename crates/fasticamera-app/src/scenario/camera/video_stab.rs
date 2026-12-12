//! Сценарий приёмки сессии 07 (`video-stab-probe` и `video-stab-handheld`):
//! проверяет живую GPU-стабилизацию в `VideoFastIsp`, `look-ahead = 3` с `flush()` на `Detach`,
//! режим считывания `4:3@60`, переключение `OIS = ON (HybridWithOis)` vs `OIS = OFF (PureGyro)`,
//! `4K30 Horizon Leveling` (`FixedScale 1.32×`, ±31°) и `1080p60 360° Horizon Lock`. `Horizon` в 4K доступен только
//! до 30 к/с (решение владельца 10.12.2026), поэтому клип 4K Leveling идёт на 4K30: разовый взвод записи сам
//! переводит камеру на частоту профиля (`arming_plan`: `frame_rate = capture_fps`).

use std::sync::Arc;
use std::time::Duration;

use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::VideoProbeChainMode;
use serde::Serialize;
use shell_contract::commands::CommandOutcome;
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptKind};
use shell_contract::permission::AudioPermission;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, ResolvedVideoProfile, StabilizationMode, StorageDestination,
    VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    resolve_video_profile,
};
use video_output::CoordinatorAction;
use video_stabilization::OisCompensationMode;

use super::detail::emit_details;
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::video_pool_reserve::{release_scenario_pool_demand, reserve_scenario_pool};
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
const PROBE_CLIP_DURATION_MS: u64 = 2_500;
const HANDHELD_CLIP_DURATION_MS: u64 = 7_500;
const OUTPUT_DIR: &str = "video_stab_probe";

/// Вариант запуска сценария стабилизации.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoStabRunKind {
    /// Короткий автоматический прогон с жёсткой проверкой VVL, лизингов, flush и zero-copy.
    Probe,
    /// Удлинённый ручной прогон с подсказками оператору (ходьба/лестница, наклон ±7.5°/±20°, 90°).
    Handheld,
}

impl VideoStabRunKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Probe => "video-stab-probe",
            Self::Handheld => "video-stab-handheld",
        }
    }

    const fn clip_duration_ms(self) -> u64 {
        match self {
            Self::Probe => PROBE_CLIP_DURATION_MS,
            Self::Handheld => HANDHELD_CLIP_DURATION_MS,
        }
    }
}

pub struct VideoStabScenario {
    kind: VideoStabRunKind,
    run: Option<VideoStabRun>,
}

impl VideoStabScenario {
    pub fn new(kind: VideoStabRunKind) -> Self {
        Self { kind, run: None }
    }
}

#[derive(Clone)]
struct StabClipJob {
    label: &'static str,
    profile: ResolvedVideoProfile,
    ois_mode: OisCompensationMode,
    handheld_prompt: (&'static str, &'static str),
    output_path: String,
}

#[derive(Debug, Clone, Serialize)]
struct StabClipEntry {
    label: &'static str,
    mode: String,
    ois_mode: &'static str,
    readout_aspect: &'static str,
    encoded_video_frames: u64,
    frames_composed: u64,
    stop_tail_timeouts: u64,
    stabilizer_degraded_frames: u64,
    cpu_video_frame_copies: u64,
    leaked_leases_delta: u64,
    camera_lost_frames: u64,
    encoder_busy_drops: u64,
    file_size_bytes: u64,
    file_path: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct VideoStabReport {
    kind: &'static str,
    clips_total: usize,
    clips_passed: usize,
    clips_failed: usize,
    readout_aspect: String,
    cpu_video_frame_copies: u64,
    leaked_leases: u64,
    frames_leaked: u64,
    clips_summary: Vec<String>,
    validation_state: Option<ValidationState>,
    validation_errors: u64,
    validation_warnings: u64,
    violations: Vec<String>,
}

#[derive(Clone, Copy)]
struct ClipBaseline {
    composed: u64,
    /// Накопительный счётчик таймаутов хвоста стопа рендера на старте клипа.
    stop_tail_timeouts: u64,
    leaked_leases: u64,
    readout_aspect: &'static str,
}

enum Phase {
    WaitingAudioPermission { deadline: Deadline },
    PreparingViewfinder,
    WaitingFirstFrame { baseline_composed: u64, timeout: Deadline },
    RecordingClip { until: Deadline },
}

struct VideoStabRun {
    kind: VideoStabRunKind,
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<StabClipJob>,
    current_idx: usize,
    baseline: ClipBaseline,
    clips: Vec<StabClipEntry>,
    phase: Phase,
    report: VideoStabReport,
    finished: bool,
}

impl ObservingScenario for VideoStabScenario {
    fn name(&self) -> &'static str {
        self.kind.name()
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
        let pool_demand_control = camera.raw_stream().video_pool_demand_control();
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
        .with_video_pool_plan(camera.video_pool_plan())
        .with_video_pool_demand_control(pool_demand_control);

        let jobs = build_stab_jobs(self.kind);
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
            match start_vf_4x3_60(context, running, &vf_base_step, vf_timing) {
                Ok(session) => (Some(session), Phase::PreparingViewfinder),
                Err(msg) => return ScenarioStep::Finished(failed(msg)),
            }
        };

        self.run = Some(VideoStabRun {
            kind: self.kind,
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs,
            current_idx: 0,
            baseline: ClipBaseline {
                composed: 0,
                stop_tail_timeouts: 0,
                leaked_leases: 0,
                readout_aspect: "unknown",
            },
            clips: Vec::new(),
            phase,
            report: VideoStabReport {
                kind: self.kind.name(),
                readout_aspect: "unknown".to_owned(),
                ..VideoStabReport::default()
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
                    match start_vf_4x3_60(context, running, &run.vf_base_step, run.vf_timing) {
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

impl VideoStabScenario {
    fn finish_now(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(mut run) = self.run.take() else {
            return ScenarioStep::Finished(failed("потеряно состояние сценария"));
        };
        let _ = context.services.operator_prompt.clear();
        if !run.finished {
            let _ = run.recorder.stop_and_finalize(
                VideoStopReason::UserStopped,
                &*context.gpu.render,
                CODEC_FINISH_TIMEOUT,
            );
        }

        let mut report = run.report;
        release_scenario_pool_demand(context);
        let counters = context.camera.raw_stream().counters();
        report.leaked_leases = counters.leaked_leases;
        report.frames_leaked = counters.frames_leaked;
        if counters.leaked_leases > 0 || counters.frames_leaked > 0 {
            report.violations.push(format!(
                "утечка лизингов RAW: leaked_leases={}, frames_leaked={}",
                counters.leaked_leases, counters.frames_leaked
            ));
        }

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

        report.clips_total = run.clips.len();
        report.clips_passed = run.clips.iter().filter(|entry| entry.error.is_none()).count();
        report.clips_failed = report.clips_total.saturating_sub(report.clips_passed);
        report.clips_summary = run
            .clips
            .iter()
            .map(|entry| {
                format!(
                    "{}:{}:tail_timeout={}:deg={}:{}",
                    entry.label,
                    entry.mode,
                    entry.stop_tail_timeouts,
                    entry.stabilizer_degraded_frames,
                    entry.file_size_bytes
                )
            })
            .collect();
        let items: Vec<_> = run
            .clips
            .iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect();
        if !items.is_empty() {
            emit_details(context, "detail_video_stab_clips", items);
        }
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl VideoStabRun {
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
                        until: Deadline::after_millis(context.now, self.kind.clip_duration_ms()),
                    };
                }
                false
            }
            Phase::RecordingClip { until } => {
                if !until.is_expired(context.now) {
                    return false;
                }
                if self.kind == VideoStabRunKind::Handheld {
                    let _ = context.services.operator_prompt.clear();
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
        self.recorder.set_ois_mode(job.ois_mode);

        let readout_aspect = context
            .camera
            .running()
            .ok()
            .and_then(|r| match r.handle().status().state {
                camera_core::CameraState::Streaming { stream } => Some(readout_tag(stream.stream.readout)),
                _ => None,
            })
            .unwrap_or("unknown");
        self.report.readout_aspect = readout_aspect.to_owned();

        let (composed, stop_tail_timeouts) = render_obs
            .and_then(|s| s.backend.viewfinder.as_ref())
            .map_or((0, 0), |vf| {
                (vf.video_probe.frames_composed, vf.video_probe.stop_tail_timeouts)
            });
        let leaked_leases = context.camera.raw_stream().counters().leaked_leases;
        self.baseline = ClipBaseline {
            composed,
            stop_tail_timeouts,
            leaked_leases,
            readout_aspect,
        };

        if self.kind == VideoStabRunKind::Handheld {
            let (title, detail) = job.handheld_prompt;
            let _ = context
                .services
                .operator_prompt
                .show(&OperatorPrompt::new(OperatorPromptKind::Act, title, detail));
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
            self.clips.push(StabClipEntry {
                label: job.label,
                mode: stab_mode_tag(job.profile.stabilization),
                ois_mode: ois_mode_tag(job.ois_mode),
                readout_aspect,
                encoded_video_frames: 0,
                frames_composed: 0,
                stop_tail_timeouts: 0,
                stabilizer_degraded_frames: 0,
                cpu_video_frame_copies: 0,
                leaked_leases_delta: 0,
                camera_lost_frames: 0,
                encoder_busy_drops: 0,
                file_size_bytes: 0,
                file_path: job.output_path,
                error: Some(msg.clone()),
            });
            self.report.violations.push(msg);
            return true;
        }
        context.emit_stage("stab_clip_started", stage_fields([("clip", job.label.into())]));
        self.phase = Phase::WaitingFirstFrame {
            baseline_composed: composed,
            timeout: Deadline::after_millis(context.now, WARMUP_TIMEOUT_MS),
        };
        false
    }

    fn finish_current_job(&mut self, context: &mut ScenarioContext<'_>, reason: VideoStopReason) {
        let job = &self.jobs[self.current_idx];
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
                let (after_composed, after_tail_timeouts, after_degraded, stab_still_active) =
                    match context.gpu.render.observe() {
                        RenderObservation::Live { status, .. } => {
                            status.backend.viewfinder.as_ref().map_or((0, 0, 0, false), |vf| {
                                (
                                    vf.video_probe.frames_composed,
                                    vf.video_probe.stop_tail_timeouts,
                                    vf.video_probe.stabilizer_degraded_frames,
                                    vf.video_probe.stabilization_active,
                                )
                            })
                        }
                        RenderObservation::Unavailable { .. } => (0, 0, 0, false),
                    };
                let frames_composed = after_composed.saturating_sub(self.baseline.composed);
                // D1: хвост look-ahead дописывают следующие кадры камеры; таймаут хвоста = недописанный файл.
                let tail_timeouts = after_tail_timeouts.saturating_sub(self.baseline.stop_tail_timeouts);
                let degraded = after_degraded;
                let leaked_delta = context
                    .camera
                    .raw_stream()
                    .counters()
                    .leaked_leases
                    .saturating_sub(self.baseline.leaked_leases);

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
                    if stab_still_active {
                        let msg = format!("{}: stabilization_active осталась true после Detach", job.label);
                        self.report.violations.push(msg.clone());
                        entry_err = Some(msg);
                    }
                    if tail_timeouts > 0 {
                        let msg = format!(
                            "{}: хвост записи не дописан до границы стопа ({tail_timeouts})",
                            job.label
                        );
                        self.report.violations.push(msg.clone());
                        entry_err = Some(msg);
                    }
                    if job.profile.stabilization != StabilizationMode::Off && degraded > 5 {
                        let msg = format!(
                            "{}: деградация стабилизатора на {degraded} из {frames_composed} кадров",
                            job.label
                        );
                        self.report.violations.push(msg.clone());
                        entry_err = Some(msg);
                    }
                    if leaked_delta > 0 {
                        let msg = format!("{}: утечка лизингов {leaked_delta}", job.label);
                        self.report.violations.push(msg.clone());
                        entry_err = Some(msg);
                    }
                    self.clips.push(StabClipEntry {
                        label: job.label,
                        mode: stab_mode_tag(job.profile.stabilization),
                        ois_mode: ois_mode_tag(job.ois_mode),
                        readout_aspect: self.baseline.readout_aspect,
                        encoded_video_frames: saved.telemetry.encoded_video_frames,
                        frames_composed,
                        stop_tail_timeouts: tail_timeouts,
                        stabilizer_degraded_frames: degraded,
                        cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
                        leaked_leases_delta: leaked_delta,
                        camera_lost_frames: saved.telemetry.camera_lost_frames,
                        encoder_busy_drops: saved.telemetry.encoder_busy_drops,
                        file_size_bytes: saved.telemetry.bytes_written,
                        file_path: saved.file_path.unwrap_or_else(|| job.output_path.clone()),
                        error: entry_err,
                    });
                } else if let Some(why) = err_text {
                    let msg = format!("{}: {why}", job.label);
                    self.report.violations.push(msg.clone());
                    self.clips.push(StabClipEntry {
                        label: job.label,
                        mode: stab_mode_tag(job.profile.stabilization),
                        ois_mode: ois_mode_tag(job.ois_mode),
                        readout_aspect: self.baseline.readout_aspect,
                        encoded_video_frames: 0,
                        frames_composed,
                        stop_tail_timeouts: tail_timeouts,
                        stabilizer_degraded_frames: degraded,
                        cpu_video_frame_copies: 0,
                        leaked_leases_delta: leaked_delta,
                        camera_lost_frames: 0,
                        encoder_busy_drops: 0,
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

fn readout_tag(aspect: ReadoutAspect) -> &'static str {
    match aspect {
        ReadoutAspect::FourByThree => "4:3",
        ReadoutAspect::SixteenByNine => "16:9",
    }
}

fn stab_mode_tag(mode: StabilizationMode) -> String {
    match mode {
        StabilizationMode::Off => "off",
        StabilizationMode::Standard => "standard",
        StabilizationMode::Action => "action",
        StabilizationMode::Horizon => "horizon",
    }
    .to_owned()
}

fn ois_mode_tag(mode: OisCompensationMode) -> &'static str {
    match mode {
        OisCompensationMode::HybridWithOis => "hybrid_with_ois",
        OisCompensationMode::PureGyro => "pure_gyro",
    }
}

fn start_vf_4x3_60(
    context: &ScenarioContext<'_>,
    running: &RunningCamera,
    base_step: &ResolvedStep,
    timing: SessionTiming,
) -> Result<ViewfinderSession, String> {
    // Запас пула — под самый глубокий режим при бюджетах запуска на частоте этого потока (60 к/с), а не потолок.
    reserve_scenario_pool(context, video_contract::VideoFps::Fps60);
    let mut step = base_step.clone();
    let rate = TargetFrameRate::new(60).map_err(|err| err.to_string())?;
    step.mode = StreamMode {
        readout: ReadoutAspect::FourByThree,
        frame_rate: rate,
        ..base_step.mode
    };
    ViewfinderSession::start(context, running, &step, timing).map_err(|err| err.describe())
}

fn build_stab_jobs(kind: VideoStabRunKind) -> Vec<StabClipJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let dir = match kind {
        VideoStabRunKind::Probe => OUTPUT_DIR,
        VideoStabRunKind::Handheld => "video_stab_handheld",
    };
    let make = |label: &'static str,
                res: VideoResolution,
                fps: VideoFps,
                stabilization: StabilizationMode,
                ois_mode: OisCompensationMode,
                handheld_prompt: (&'static str, &'static str)| {
        let req = VideoProfileRequest {
            resolution: res,
            fps,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            stabilization,
            ..VideoProfileRequest::default()
        };
        StabClipJob {
            label,
            profile: resolve_video_profile(&req, &limits),
            ois_mode,
            handheld_prompt,
            output_path: format!("{dir}/{label}.mp4"),
        }
    };
    vec![
        make(
            "off_4k60",
            VideoResolution::Uhd4K,
            VideoFps::Fps60,
            StabilizationMode::Off,
            OisCompensationMode::HybridWithOis,
            ("ШАГ 1/5: СТАБ ВЫКЛ (4K60)", "Пройдитесь обычным шагом (~7 с)"),
        ),
        make(
            "action_4k60_ois_on",
            VideoResolution::Uhd4K,
            VideoFps::Fps60,
            StabilizationMode::Action,
            OisCompensationMode::HybridWithOis,
            ("ШАГ 2/5: ACTION + OIS ON", "Пройдитесь с тем же темпом (~7 с)"),
        ),
        make(
            "action_4k60_ois_off",
            VideoResolution::Uhd4K,
            VideoFps::Fps60,
            StabilizationMode::Action,
            OisCompensationMode::PureGyro,
            ("ШАГ 3/5: ACTION + OIS OFF", "Пройдитесь с тем же темпом (~7 с)"),
        ),
        make(
            // `Horizon` в 4K выше 30 к/с недоступен (решение владельца 10.12.2026): 4K Leveling проверяем на 4K30.
            "horizon_4k30",
            VideoResolution::Uhd4K,
            VideoFps::Fps30,
            StabilizationMode::Horizon,
            OisCompensationMode::HybridWithOis,
            ("ШАГ 4/5: 4K30 HORIZON LEVELING", "Наклоните телефон на ±25°"),
        ),
        make(
            "horizon360_1080p60",
            VideoResolution::P1080,
            VideoFps::Fps60,
            StabilizationMode::Horizon,
            OisCompensationMode::HybridWithOis,
            ("ШАГ 5/5: 1080p 360° LOCK", "Покрутите телефон на 45–90° вдоль оси"),
        ),
    ]
}
