//! Сценарий `video-probe` (сессия 06a): измерительная проба 4K60 записи видео (Vulkan Surface →
//! MediaCodec HEVC HLG10/SDR8 + AudioRecord → MP4).
//!
//! Поддерживает три режима (`camera.scenarios.video_probe.mode`):
//! * `single` — одиночный прогон заданной длительности (`duration_ms`);
//! * `endurance` — длинный прогон с минутными снимками тепла/тока/частоты и подсказками хлопков;
//! * `ab_power` — парный A/B-замер батареи и GPU (`OFF` vs `ON`, [`VideoProbeAbRunner`]).
//!
//! Разрешение микрофона (`RECORD_AUDIO`) запрашивается ТОЛЬКО внутри этого сценария и только при
//! `audio = true` (решение DN73). Порядок остановки строгий: сначала `VideoProbeCommand::Detach` с
//! подтверждением потока рендера, и лишь затем `VideoProbeSession::finish`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use render_loop::viewfinder::VideoProbeCommandOutcome;

use crate::viewfinder_control::SCENARIO_VIDEO_COMMANDS_PER_TRANSITION;
use shell_contract::commands::CommandOutcome;
use shell_contract::permission::AudioPermission;
use shell_contract::power::PowerSampling;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_probe::{
    VideoProbeDropRecord, VideoProbeFailure, VideoProbeOutcome, VideoProbeRecorderService, VideoProbeRuntimeState,
    VideoProbeSession, VideoProbeSpec,
};

use super::detail::{EVENTS_IN_REPORT_LIMIT, emit_details};
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::video_probe_ab::{AbTickResult, VideoProbeAbRunner};
use super::video_probe_report::{
    VideoProbeGpuSummary, VideoProbeObservation, cleanup_probe_file, cmd_total, scenario_video_fps,
};
use super::video_probe_telemetry::{ClapPromptTracker, drain_latest_battery_ma, record_minute_snapshot};
use super::video_probe_verdict::evaluate_video_probe;
use super::viewfinder_metrics::GpuTimeMs;
use super::viewfinder_session::{SessionTick, SessionTiming, ViewfinderSession};
use crate::camera_presentation::CameraPresentation;
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::power_measurement::{PowerSettings, ThermalSnapshot};
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::video_probe_config::{VideoProbeConfig, VideoProbeRunMode};

const AUDIO_PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const RENDER_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const FINISH_CODEC_TIMEOUT: Duration = Duration::from_secs(10);

/// Сценарий `video-probe` для `ObservingScenario`.
#[derive(Default)]
pub struct VideoProbeScenario {
    run: Option<ProbeRun>,
}

impl VideoProbeScenario {
    pub fn new() -> Self {
        Self::default()
    }
}

struct ProbeRun {
    config: VideoProbeConfig,
    power: PowerSettings,
    vf_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    audio_permission_granted: bool,
    phase: Phase,
    obs: VideoProbeObservation,
    submitted_sensor_ns: Vec<i64>,
    drops: Vec<VideoProbeDropRecord>,
    last_submitted_seq: u64,
    last_drop_seq: u64,
    baseline_composed: u64,
    last: Option<Box<CameraPresentation>>,
    ab_runner: Option<VideoProbeAbRunner>,
    power_sampling: Option<PowerSampling>,
    last_battery_ma: Option<f64>,
}

enum Phase {
    OpeningCamera,
    WaitingAudioPermission {
        deadline: Deadline,
    },
    SetupFailed,
    Attaching {
        session: Box<dyn VideoProbeSession>,
        spec: VideoProbeSpec,
        cmd_before: u64,
        started_at: Instant,
    },
    Recording {
        session: Box<dyn VideoProbeSession>,
        spec: VideoProbeSpec,
        started_at: Instant,
        next_minute_at: Instant,
        minutes_taken: u32,
        clap_state: ClapPromptTracker,
    },
    Detaching {
        session: Box<dyn VideoProbeSession>,
        spec: VideoProbeSpec,
        cmd_before: u64,
        started_at: Instant,
        stop_reason: StopReason,
    },
    RunningAb,
}

#[derive(Debug, Clone)]
enum StopReason {
    Completed,
    Thermal(ThermalStatus),
    RuntimeFailure(VideoProbeFailure),
}

enum StepAction {
    Continue,
    Done,
}

impl ProbeRun {
    fn on_tick(&mut self, context: &mut ScenarioContext<'_>, running: &RunningCamera) -> StepAction {
        if matches!(self.phase, Phase::SetupFailed) {
            return StepAction::Done;
        }
        let Some(viewfinder) = self.viewfinder.as_mut() else {
            // Пока ждём диалог `RECORD_AUDIO`, камеру не открываем — иначе `onPause` диалога прервёт поток.
            if let Phase::WaitingAudioPermission { deadline } = self.phase
                && deadline.is_expired(context.now)
            {
                self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                    reason: VideoProbeFailure::AudioPermissionDenied.to_string(),
                });
                return StepAction::Done;
            }
            return StepAction::Continue;
        };
        let tick = viewfinder.tick(context, running);
        for stage in viewfinder.take_stages() {
            context.emit_stage(stage.stage, stage.fields);
        }
        let presentation = match tick {
            SessionTick::Preparing => return StepAction::Continue,
            SessionTick::Failed(failure) => {
                self.obs.camera_failure = Some(failure);
                self.abort_active_session();
                return StepAction::Done;
            }
            SessionTick::BecameLive(pres) => pres,
            SessionTick::Live(pres) => pres,
        };

        self.obs.sensor_fps_end = running
            .handle()
            .status()
            .stream
            .measured_frames_per_second
            .unwrap_or(0.0);
        self.absorb_render_events(&presentation);
        self.last = Some(presentation);

        let Some(service) = context.services.video_probe.clone() else {
            self.obs.setup_error = Some("VideoProbeRecorderService не подключён в ShellServices".to_owned());
            return StepAction::Done;
        };

        // Берём снимок презентации локально (из `self.last`), чтобы не конфликтовать с `&mut self`.
        let cmd_total_now = self.last.as_ref().map_or(0, |p| cmd_total(&p.video_probe_commands));
        let last_cmd_outcome = self
            .last
            .as_ref()
            .and_then(|p| p.video_probe_commands.last.as_ref().map(|r| r.outcome.clone()));
        let gpu_failed_error = self
            .last
            .as_ref()
            .and_then(|p| p.viewfinder.as_ref())
            .filter(|vf| vf.video_probe.failed)
            .and_then(|vf| vf.video_probe.last_error.clone());

        let prev_phase = std::mem::replace(&mut self.phase, Phase::OpeningCamera);
        match prev_phase {
            Phase::SetupFailed => StepAction::Done,
            Phase::OpeningCamera => {
                if self.config.audio && !self.audio_permission_granted && !service.has_audio_permission() {
                    match service.request_audio_permission() {
                        CommandOutcome::Queued => {
                            context.emit_stage("requesting_audio_permission", stage_fields([]));
                            self.phase = Phase::WaitingAudioPermission {
                                deadline: Deadline::after_millis(
                                    context.now,
                                    u64::try_from(AUDIO_PERMISSION_TIMEOUT.as_millis()).unwrap_or(60_000),
                                ),
                            };
                            return StepAction::Continue;
                        }
                        other => {
                            self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                                reason: format!("запрос RECORD_AUDIO отвергнут платформой: {other:?}"),
                            });
                            return StepAction::Done;
                        }
                    }
                }
                self.start_after_permissions(context, service.as_ref(), cmd_total_now)
            }
            Phase::WaitingAudioPermission { deadline } => {
                if deadline.is_expired(context.now) {
                    self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                        reason: VideoProbeFailure::AudioPermissionDenied.to_string(),
                    });
                    return StepAction::Done;
                }
                self.phase = Phase::WaitingAudioPermission { deadline };
                StepAction::Continue
            }
            Phase::Attaching {
                session,
                spec,
                cmd_before,
                started_at,
            } => {
                if cmd_total_now > cmd_before {
                    match last_cmd_outcome {
                        Some(VideoProbeCommandOutcome::Applied) => {
                            context.emit_stage(
                                "recording_started",
                                stage_fields([
                                    ("codec", self.obs.codec.clone().into()),
                                    ("format", self.obs.format.clone().into()),
                                    ("duration_ms", self.config.duration_ms.into()),
                                ]),
                            );
                            if let Some(vf) = self.last.as_ref().and_then(|p| p.viewfinder.as_ref()) {
                                self.obs.display_timing_supported = vf.video_probe.display_timing_supported;
                            }
                            self.power_sampling = context.services.power.start_sampling(self.power.sampling).ok();
                            let clap_state = ClapPromptTracker::new(self.config.clap_prompts);
                            self.phase = Phase::Recording {
                                session,
                                spec,
                                started_at: context.now,
                                next_minute_at: context.now + Duration::from_millis(self.config.snapshot_interval_ms),
                                minutes_taken: 0,
                                clap_state,
                            };
                            StepAction::Continue
                        }
                        other => {
                            session.abort();
                            cleanup_probe_file(Some(&spec.output_path), false);
                            self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                                reason: format!("Attach отклонён рендером: {other:?}"),
                            });
                            StepAction::Done
                        }
                    }
                } else if context.now.saturating_duration_since(started_at) > RENDER_COMMAND_TIMEOUT {
                    let _ = context.gpu.detach_video_probe_for_scenario();
                    session.abort();
                    cleanup_probe_file(Some(&spec.output_path), false);
                    self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                        reason: "таймаут подтверждения Attach потоком рендера".to_owned(),
                    });
                    StepAction::Done
                } else {
                    self.phase = Phase::Attaching {
                        session,
                        spec,
                        cmd_before,
                        started_at,
                    };
                    StepAction::Continue
                }
            }
            Phase::Recording {
                session,
                spec,
                started_at,
                mut next_minute_at,
                mut minutes_taken,
                mut clap_state,
            } => {
                drain_latest_battery_ma(self.power_sampling.as_ref(), &mut self.last_battery_ma);
                if let VideoProbeRuntimeState::Failed(failure) = session.poll_state() {
                    return self.begin_detach(
                        context,
                        session,
                        spec,
                        cmd_total_now,
                        StopReason::RuntimeFailure(failure),
                    );
                }
                if let Some(reason) = gpu_failed_error {
                    return self.begin_detach(
                        context,
                        session,
                        spec,
                        cmd_total_now,
                        StopReason::RuntimeFailure(VideoProbeFailure::EncoderFailedMidStream { reason }),
                    );
                }
                let thermal = ThermalSnapshot::read(context.services.thermal.as_ref());
                if let Some(status) = thermal.status
                    && status >= ThermalStatus::Critical
                {
                    return self.begin_detach(context, session, spec, cmd_total_now, StopReason::Thermal(status));
                }
                let elapsed = context.now.saturating_duration_since(started_at);
                if self.config.mode == VideoProbeRunMode::Endurance && context.now >= next_minute_at {
                    minutes_taken += 1;
                    record_minute_snapshot(
                        context,
                        &mut self.obs,
                        minutes_taken,
                        self.baseline_composed,
                        self.last.as_deref(),
                        thermal,
                        self.last_battery_ma,
                    );
                    next_minute_at += Duration::from_millis(self.config.snapshot_interval_ms);
                }
                clap_state = clap_state.update(context, elapsed, self.config.duration_ms, &mut self.obs);
                if elapsed >= Duration::from_millis(self.config.duration_ms) {
                    clap_state.clear_if_active(context);
                    return self.begin_detach(context, session, spec, cmd_total_now, StopReason::Completed);
                }
                self.phase = Phase::Recording {
                    session,
                    spec,
                    started_at,
                    next_minute_at,
                    minutes_taken,
                    clap_state,
                };
                StepAction::Continue
            }
            Phase::Detaching {
                session,
                spec,
                cmd_before,
                started_at,
                stop_reason,
            } => {
                if cmd_total_now > cmd_before
                    || context.now.saturating_duration_since(started_at) > RENDER_COMMAND_TIMEOUT
                {
                    let finish_res = session.finish(FINISH_CODEC_TIMEOUT);
                    self.finalize_recording(spec, stop_reason, finish_res);
                    StepAction::Done
                } else {
                    self.phase = Phase::Detaching {
                        session,
                        spec,
                        cmd_before,
                        started_at,
                        stop_reason,
                    };
                    StepAction::Continue
                }
            }
            Phase::RunningAb => {
                self.phase = Phase::RunningAb;
                let (Some(ab), Some(pres)) = (self.ab_runner.as_mut(), self.last.as_ref()) else {
                    return StepAction::Continue;
                };
                match ab.tick(context, service.as_ref(), pres) {
                    AbTickResult::Continue => StepAction::Continue,
                    AbTickResult::Finished(report) => {
                        self.obs.ab_power = Some(*report);
                        StepAction::Done
                    }
                }
            }
        }
    }

    fn on_event(&mut self, event: ObservedEvent, context: &mut ScenarioContext<'_>) -> StepAction {
        let Phase::WaitingAudioPermission { .. } = self.phase else {
            return StepAction::Continue;
        };
        let Some(answer) = event.audio_permission else {
            return StepAction::Continue;
        };
        match answer {
            AudioPermission::Granted => {
                self.audio_permission_granted = true;
                if self.viewfinder.is_none() {
                    let Ok(running) = context.camera.running() else {
                        self.obs.setup_error = Some("камера недоступна после выдачи RECORD_AUDIO".to_owned());
                        return StepAction::Done;
                    };
                    match ViewfinderSession::start(context, running, &self.vf_step, self.vf_timing) {
                        Ok(session) => {
                            self.viewfinder = Some(session);
                            self.phase = Phase::OpeningCamera;
                            return StepAction::Continue;
                        }
                        Err(failure) => {
                            self.obs.camera_failure = Some(failure);
                            return StepAction::Done;
                        }
                    }
                }
                let Some(service) = context.services.video_probe.clone() else {
                    self.obs.setup_error = Some("VideoProbeRecorderService не подключён".to_owned());
                    return StepAction::Done;
                };
                let cmd_total_now = self.last.as_ref().map_or(0, |p| cmd_total(&p.video_probe_commands));
                self.start_after_permissions(context, service.as_ref(), cmd_total_now)
            }
            AudioPermission::Denied | AudioPermission::DeniedPermanently | AudioPermission::Cancelled => {
                self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                    reason: VideoProbeFailure::AudioPermissionDenied.to_string(),
                });
                StepAction::Done
            }
        }
    }

    fn start_after_permissions(
        &mut self,
        context: &mut ScenarioContext<'_>,
        service: &dyn VideoProbeRecorderService,
        cmd_before: u64,
    ) -> StepAction {
        if self.config.mode == VideoProbeRunMode::AbPower {
            match VideoProbeAbRunner::start(context, &self.config, self.power) {
                Ok(runner) => {
                    self.ab_runner = Some(runner);
                    self.phase = Phase::RunningAb;
                    return StepAction::Continue;
                }
                Err(err) => {
                    self.obs.setup_error = Some(err);
                    return StepAction::Done;
                }
            }
        }
        let spec = match self.config.build_spec(match self.config.mode {
            VideoProbeRunMode::Endurance => "endurance",
            _ => "single",
        }) {
            Ok(spec) => spec,
            Err(err) => {
                self.obs.setup_error = Some(err);
                return StepAction::Done;
            }
        };
        let mut session = match service.open(&spec) {
            Ok(session) => session,
            Err(failure) => {
                cleanup_probe_file(Some(&spec.output_path), false);
                self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                    reason: failure.to_string(),
                });
                return StepAction::Done;
            }
        };
        let Some(surface) = session.take_input_surface() else {
            session.abort();
            cleanup_probe_file(Some(&spec.output_path), false);
            self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                reason: "сессия не выдала входную Surface".to_owned(),
            });
            return StepAction::Done;
        };
        self.baseline_composed = self
            .last
            .as_ref()
            .and_then(|p| p.viewfinder.as_ref())
            .map_or(0, |vf| vf.video_probe.frames_composed);
        let Some(spec_fps) = scenario_video_fps(self.config.fps) else {
            session.abort();
            cleanup_probe_file(Some(&spec.output_path), false);
            self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                reason: format!("частота {} к/с не поддерживается видеопутём", self.config.fps),
            });
            return StepAction::Done;
        };
        let arm_spec = render_loop::viewfinder::VideoArmSpec {
            target_extent: self.config.target_extent(),
            source_frame: video_contract::VideoSourceFrame::MatchesFile,
            fps: spec_fps,
            color_mode: self.config.format.render_color_mode(),
            chain_mode: self.config.chain_mode,
            stab_margin_cells: render_loop::viewfinder::StabilizationMarginCells {
                width: self.config.stab_margin_cells[0],
                height: self.config.stab_margin_cells[1],
            },
            stabilization: render_loop::viewfinder::StabilizationRequest::Off,
            dual_cam: render_loop::viewfinder::DualCamArm::Off,
            framing: video_stabilization::FramingPolicy::FullFieldOfView,
        };
        let delivery = context.gpu.attach_video_probe_for_scenario(arm_spec, surface);
        if !delivery.is_delivered() {
            session.abort();
            cleanup_probe_file(Some(&spec.output_path), false);
            self.obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                reason: format!("команда Attach не доставлена рендеру: {delivery:?}"),
            });
            return StepAction::Done;
        }
        self.phase = Phase::Attaching {
            session,
            spec,
            // Переход — две команды (`Arm` + `AttachEncoder`): ждём вторую.
            cmd_before: cmd_before + SCENARIO_VIDEO_COMMANDS_PER_TRANSITION - 1,
            started_at: context.now,
        };
        StepAction::Continue
    }

    fn begin_detach(
        &mut self,
        context: &ScenarioContext<'_>,
        session: Box<dyn VideoProbeSession>,
        spec: VideoProbeSpec,
        cmd_before: u64,
        stop_reason: StopReason,
    ) -> StepAction {
        let _ = context.gpu.detach_video_probe_for_scenario();
        self.phase = Phase::Detaching {
            session,
            spec,
            // Переход — две команды (`DetachEncoder` + `Disarm`): ждём вторую.
            cmd_before: cmd_before + SCENARIO_VIDEO_COMMANDS_PER_TRANSITION - 1,
            started_at: context.now,
            stop_reason,
        };
        StepAction::Continue
    }

    fn finalize_recording(
        &mut self,
        spec: VideoProbeSpec,
        stop_reason: StopReason,
        finish_res: Result<shell_contract::video_probe::VideoProbeTrackStats, VideoProbeFailure>,
    ) {
        if let Some(vf) = self.last.as_ref().and_then(|p| p.viewfinder.as_ref()) {
            self.obs.apply_sink_diagnostics(&vf.video_probe, self.baseline_composed);
            self.obs.gpu_times = VideoProbeGpuSummary {
                isp: vf.gpu_time.isp_dispatch.as_ref().map(GpuTimeMs::of),
                compose: vf.gpu_time.compose.as_ref().map(GpuTimeMs::of),
                frame_total: vf.gpu_time.frame_total.as_ref().map(GpuTimeMs::of),
            };
        }
        let mut by_reason: BTreeMap<String, u64> = BTreeMap::new();
        for d in &self.drops {
            let key = serde_json::to_value(d.reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{:?}", d.reason));
            *by_reason.entry(key).or_insert(0) += 1;
        }
        let dropped = u64::try_from(self.drops.len()).unwrap_or(0);
        let denom = self.obs.frames_submitted_to_surface + dropped;
        self.obs.dropped_frames_total = dropped;
        self.obs.drop_ratio = if denom > 0 {
            (dropped as f64) / (denom as f64)
        } else {
            0.0
        };
        self.obs.drops_by_reason = by_reason;

        match (&stop_reason, finish_res) {
            (StopReason::Completed, Ok(stats)) => {
                self.obs.apply_track_stats(&stats, &self.submitted_sensor_ns);
                self.obs.outcome = Some(if dropped == 0 {
                    VideoProbeOutcome::Recorded { stats }
                } else {
                    VideoProbeOutcome::RecordedWithDrops { stats, drops: dropped }
                });
            }
            (StopReason::Thermal(status), Ok(partial)) => {
                self.obs.apply_track_stats(&partial, &self.submitted_sensor_ns);
                self.obs.outcome = Some(VideoProbeOutcome::ThermalAborted {
                    status: *status,
                    partial,
                });
            }
            (StopReason::RuntimeFailure(failure), finish_out) => {
                let partial = finish_out.unwrap_or_default();
                self.obs.apply_track_stats(&partial, &self.submitted_sensor_ns);
                self.obs.outcome = Some(match failure {
                    VideoProbeFailure::StorageFull { reason } => VideoProbeOutcome::StorageFull {
                        reason: reason.clone(),
                        partial,
                    },
                    other => VideoProbeOutcome::EncoderFailedMidStream {
                        reason: other.to_string(),
                        partial,
                    },
                });
            }
            (_, Err(failure)) => {
                let partial = shell_contract::video_probe::VideoProbeTrackStats::default();
                self.obs.outcome = Some(match failure {
                    VideoProbeFailure::StorageFull { reason } => VideoProbeOutcome::StorageFull { reason, partial },
                    other => VideoProbeOutcome::EncoderFailedMidStream {
                        reason: other.to_string(),
                        partial,
                    },
                });
            }
        }
        cleanup_probe_file(Some(&spec.output_path), self.config.keep_file);
        if self.config.keep_file {
            self.obs.output_path = Some(spec.output_path);
        }
    }

    fn absorb_render_events(&mut self, presentation: &CameraPresentation) {
        let Some(vf) = &presentation.viewfinder else {
            return;
        };
        for stamp in &vf.video_probe.submitted_stamps {
            if stamp.seq > self.last_submitted_seq {
                self.last_submitted_seq = stamp.seq;
                self.submitted_sensor_ns.push(stamp.sensor_timestamp_ns);
            }
        }
        for drop in &vf.video_probe.drop_events {
            if drop.seq > self.last_drop_seq {
                self.last_drop_seq = drop.seq;
                self.drops.push(VideoProbeDropRecord {
                    sensor_timestamp_ns: drop.sensor_timestamp_ns,
                    sequence: drop.sequence,
                    reason: drop.reason,
                });
            }
        }
    }

    fn abort_active_session(&mut self) {
        let prev = std::mem::replace(&mut self.phase, Phase::OpeningCamera);
        match prev {
            Phase::Attaching { session, spec, .. }
            | Phase::Recording { session, spec, .. }
            | Phase::Detaching { session, spec, .. } => {
                session.abort();
                cleanup_probe_file(Some(&spec.output_path), false);
            }
            _ => {}
        }
        if let Some(ab) = self.ab_runner.take() {
            ab.force_abort();
        }
    }
}

impl ObservingScenario for VideoProbeScenario {
    fn name(&self) -> &'static str {
        "video-probe"
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let camera = context.camera;
        let running = match camera.running() {
            Ok(running) => running,
            Err(unavailable) => return ScenarioStep::Finished(failed(unavailable.to_string())),
        };
        let vf_config = camera.scenarios().viewfinder.clone();
        let probe_config = camera.scenarios().video_probe.clone();
        let power = match camera.scenarios().power.settings() {
            Ok(power) => power,
            Err(error) => return ScenarioStep::Finished(failed(format!("camera.scenarios.power: {error}"))),
        };
        let step = match vf_config.headroom_step() {
            Ok(step) => step,
            Err(error) => return ScenarioStep::Finished(failed(format!("camera.scenarios.viewfinder: {error}"))),
        };
        let vf_timing = SessionTiming::of(&vf_config);
        let mut obs = VideoProbeObservation::from_config(&probe_config);
        context.emit_stage(
            "started",
            stage_fields([
                ("mode", format!("{:?}", probe_config.mode).into()),
                ("width", probe_config.width.into()),
                ("height", probe_config.height.into()),
                ("fps", probe_config.fps.into()),
                ("format", obs.format.clone().into()),
            ]),
        );

        let (viewfinder, phase) = if probe_config.audio
            && let Some(service) = context.services.video_probe.as_ref()
            && !service.has_audio_permission()
        {
            match service.request_audio_permission() {
                CommandOutcome::Queued => {
                    context.emit_stage("requesting_audio_permission", stage_fields([]));
                    (
                        None,
                        Phase::WaitingAudioPermission {
                            deadline: Deadline::after_millis(
                                context.now,
                                u64::try_from(AUDIO_PERMISSION_TIMEOUT.as_millis()).unwrap_or(60_000),
                            ),
                        },
                    )
                }
                other => {
                    obs.outcome = Some(VideoProbeOutcome::EncoderStartFailed {
                        reason: format!("запрос RECORD_AUDIO отвергнут платформой: {other:?}"),
                    });
                    (None, Phase::SetupFailed)
                }
            }
        } else {
            let viewfinder = match ViewfinderSession::start(context, running, &step, vf_timing) {
                Ok(session) => session,
                Err(failure) => return ScenarioStep::Finished(failed(failure.describe())),
            };
            (Some(viewfinder), Phase::OpeningCamera)
        };

        self.run = Some(ProbeRun {
            config: probe_config,
            power,
            vf_step: step,
            vf_timing,
            viewfinder,
            audio_permission_granted: false,
            phase,
            obs,
            submitted_sensor_ns: Vec::new(),
            drops: Vec::new(),
            last_submitted_seq: 0,
            last_drop_seq: 0,
            baseline_composed: 0,
            last: None,
            ab_runner: None,
            power_sampling: None,
            last_battery_ma: None,
        });
        ScenarioStep::Continue
    }

    fn on_event(&mut self, event: ObservedEvent, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        if matches!(run.on_event(event, context), StepAction::Done) {
            return self.finish_now(context);
        }
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let camera = context.camera;
        let (Ok(running), Some(run)) = (camera.running(), self.run.as_mut()) else {
            return ScenarioStep::Continue;
        };
        if matches!(run.on_tick(context, running), StepAction::Done) {
            return self.finish_now(context);
        }
        ScenarioStep::Continue
    }
}

impl VideoProbeScenario {
    fn finish_now(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(mut run) = self.run.take() else {
            return ScenarioStep::Continue;
        };
        let _ = EVENTS_IN_REPORT_LIMIT;
        run.obs.thermal_end = Some(ThermalSnapshot::read(context.services.thermal.as_ref()));
        let violations = evaluate_video_probe(&run.obs);
        let details = vec![serde_json::to_value(&run.obs).unwrap_or_default()];
        emit_details(context, "detail_video_probe", details);
        let summary = serde_json::to_value(&run.obs).unwrap_or_default();
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}
