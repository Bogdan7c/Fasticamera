//! Сценарий приёмки сессии 08 (`video-lens-flip`) на реальном устройстве (`CPH2447`):
//!
//! 1. **Клип 1 (`4K@60`, `Standard` стаб, `LockCamera=Off`):**
//!    * старт на основной задней камере `1.0×` с прогревом соседа `KeepNeighbourWarm`;
//!    * тёплое переключение `1.0× → 0.6× → 1.0×` (`standby_promotions >= 1`);
//!    * плавный цифровой зум `1.0× → 2.0× → 4.0× → 1.0×` при постоянном выходе `3840×2160`;
//!    * переворот `back → front` внутри того же открытого MP4-файла (честный откат фронтальной
//!      камеры на `30 fps`, мягко размытый удержанный кадр в паузе `held_transition_frames > 0`,
//!      запись каждого кадра фронтальной `30 fps` дважды в `60 fps` (`front_doubled_frames > 0`), относительный поворот `180°`);
//!    * обратный переворот `front → back` с восстановлением `60 fps` и финалом MP4.
//!
//! 2. **Клип 2 (`1080p@60`, `StabilizationMode::Off`, `LockCamera=On`):**
//!    * блокировка задних камер (`rear_lens_locked == true`), попытка переключения на `0.6×`
//!      отклоняется (`lens_locked_rejections` растёт, камера остаётся на `Wide`, standby закрыт);
//!    * цифровой зум `2.0×` внутри `Wide` и переворот `back → front` работают штатно;
//!    * после `Stop` блокировка снимается (`rear_lens_locked == false`).

use std::sync::Arc;
use std::time::Duration;

use camera_contract::ids::LensFacing;
use camera_contract::zoom::{StandbyDemand, VideoLensLockPolicy, ZoomGesture};
use camera_core::{CameraEvent, CameraState};
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::VideoProbeChainMode;
use shell_contract::commands::CommandOutcome;
use shell_contract::permission::AudioPermission;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{AudioRecordingConfig, LowSpaceWarningThreshold, StorageDestination, VideoStopReason};
use video_output::CoordinatorAction;
use video_stabilization::OisCompensationMode;

use super::detail::emit_details;
use super::engine_watch::fatal_failure;
use super::progress::Deadline;
use super::result_budget::finish_within_budget;
use super::video_lens_flip_plan::{
    ClipMetricsTracker, FlipClipEntry, FlipClipJob, SavedClipCounters, VideoLensFlipReport, apply_sequence_step,
    build_jobs, evaluate_saved_clip, lock_tag, publish_lens_and_framing, start_vf_4x3_60, step_duration_ms, steps_for,
};
use super::video_pool_reserve::release_scenario_pool_demand;
use super::viewfinder_session::{SessionTick, SessionTiming, ViewfinderSession};
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::gpu_services::RenderObservation;
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::video_recording::{ProductVideoRecorder, SystemBoottimeClock, VideoStopOutcome};

const AUDIO_PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const CODEC_FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const WARMUP_TIMEOUT_MS: u64 = 8_000;

pub struct VideoLensFlipScenario {
    run: Option<VideoLensFlipRun>,
}

impl Default for VideoLensFlipScenario {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoLensFlipScenario {
    pub fn new() -> Self {
        Self { run: None }
    }
}

enum Phase {
    WaitingAudioPermission { deadline: Deadline },
    PreparingViewfinder,
    WaitingFirstFrame { timeout: Deadline },
    RunningStep { step_idx: usize, until: Deadline },
}

struct VideoLensFlipRun {
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<FlipClipJob>,
    current_idx: usize,
    metrics: ClipMetricsTracker,
    clips: Vec<FlipClipEntry>,
    phase: Phase,
    report: VideoLensFlipReport,
    finished: bool,
}

impl ObservingScenario for VideoLensFlipScenario {
    fn name(&self) -> &'static str {
        "video-lens-flip"
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let running = match context.camera.running() {
            Ok(r) => r,
            Err(unavailable) => return ScenarioStep::Finished(failed(unavailable.to_string())),
        };
        let Some(rec_service) = context.services.video_recorder.clone() else {
            return ScenarioStep::Finished(failed("VideoRecorderService не подключён в ShellServices"));
        };
        let Some(shutter_sound) = context.services.shutter_sound.clone() else {
            return ScenarioStep::Finished(failed("ShutterSoundService не подключён в ShellServices"));
        };
        let vf_config = context.camera.scenarios().viewfinder.clone();
        let vf_base_step = match vf_config.headroom_step() {
            Ok(step) => step,
            Err(err) => return ScenarioStep::Finished(failed(format!("headroom_step: {err}"))),
        };
        let vf_timing = SessionTiming::of(&vf_config);

        let mut recorder = ProductVideoRecorder::new(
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
        .with_video_pool_plan(context.camera.video_pool_plan());
        if let Some(still_services) = context.services.video_still.clone() {
            recorder = recorder.with_still_services(still_services);
        }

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
                other => return ScenarioStep::Finished(failed(format!("RECORD_AUDIO отклонён: {other:?}"))),
            }
        } else {
            match start_vf_4x3_60(context, running, &vf_base_step, vf_timing) {
                Ok(session) => (Some(session), Phase::PreparingViewfinder),
                Err(msg) => return ScenarioStep::Finished(failed(msg)),
            }
        };

        self.run = Some(VideoLensFlipRun {
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs: build_jobs(),
            current_idx: 0,
            metrics: ClipMetricsTracker::zero(),
            clips: Vec::new(),
            phase,
            report: VideoLensFlipReport {
                kind: "video-lens-flip",
                ..VideoLensFlipReport::default()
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

impl VideoLensFlipScenario {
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
        // Возвращаем экран и камеру на основную заднюю 1× без блокировки.
        if let Ok(running) = context.camera.running() {
            let _ = running.handle().set_video_lens_lock(VideoLensLockPolicy::Unlocked);
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
        }
        release_scenario_pool_demand(context);

        let mut report = run.report;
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
            report.validation_errors = Some(status.backend.validation_errors);
            report.validation_warnings = Some(status.backend.validation_warnings);
            if status.backend.validation_errors > 0 || status.backend.validation_warnings > 0 {
                report.violations.push(format!(
                    "VVL: errors={}, warnings={}",
                    status.backend.validation_errors, status.backend.validation_warnings
                ));
            }
        }

        report.clips_total = run.clips.len();
        report.clips_passed = run.clips.iter().filter(|e| e.error.is_none()).count();
        report.clips_failed = report.clips_total.saturating_sub(report.clips_passed);
        report.clips_summary = run
            .clips
            .iter()
            .map(|c| {
                format!(
                    "{}:warm={}:held={}:up={}:lock_rej={}:{}",
                    c.label,
                    c.warm_promotions,
                    c.held_transition_frames,
                    c.front_doubled_frames,
                    c.lens_locked_rejections,
                    c.file_size_bytes
                )
            })
            .collect();
        let items: Vec<_> = run.clips.iter().filter_map(|e| serde_json::to_value(e).ok()).collect();
        if !items.is_empty() {
            emit_details(context, "detail_video_lens_flip_clips", items);
        }
        report.clips = run.clips;
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl VideoLensFlipRun {
    fn tick(&mut self, context: &mut ScenarioContext<'_>) -> bool {
        if let Phase::WaitingAudioPermission { deadline } = self.phase {
            if deadline.is_expired(context.now) {
                self.report.violations.push("таймаут ожидания RECORD_AUDIO".to_owned());
                return true;
            }
            return false;
        }
        let Ok(running) = context.camera.running() else {
            return true;
        };

        // Во время фазы подготовки ждём первого живого кадра видоискателя через ViewfinderSession;
        // после старта записи намеренно НЕ вызываем viewfinder.tick(), потому что переворот back↔front
        // кратковременно уводит движок в Opening/Configured (не фатальную ошибку) и это штатно.
        if matches!(self.phase, Phase::PreparingViewfinder) {
            let Some(viewfinder) = self.viewfinder.as_mut() else {
                return false;
            };
            match viewfinder.tick(context, running) {
                SessionTick::Preparing => return false,
                SessionTick::Failed(err) => {
                    self.report.violations.push(err.describe());
                    return true;
                }
                SessionTick::BecameLive(_) | SessionTick::Live(_) => {}
            }
        } else if let Some(fatal_msg) = poll_engine_fatal(running) {
            self.report.violations.push(fatal_msg);
            self.finish_current_job(context, VideoStopReason::UserStopped);
            return true;
        }

        let thermal = context
            .thermal_policy
            .latest_reading()
            .map(|r| r.status)
            .unwrap_or(ThermalStatus::None);
        let render_obs = match context.gpu.render.observe() {
            RenderObservation::Live { status, .. } => Some(status),
            RenderObservation::Unavailable { .. } => None,
        };

        if matches!(
            self.recorder.poll_tick(thermal, render_obs.as_deref()),
            CoordinatorAction::NeedFinalize(_)
        ) {
            self.finish_current_job(context, VideoStopReason::ThermalCriticalFinalized);
            return true;
        }

        self.observe_live_camera_fps(running);

        match self.phase {
            Phase::WaitingAudioPermission { .. } => false,
            Phase::PreparingViewfinder => self.begin_current_job(context, running, render_obs.as_deref()),
            Phase::WaitingFirstFrame { timeout } => {
                let current_composed = render_obs
                    .as_ref()
                    .and_then(|s| s.backend.viewfinder.as_ref())
                    .map_or(self.metrics.baseline_composed, |vf| vf.video_probe.frames_composed);
                if current_composed > self.metrics.baseline_composed || timeout.is_expired(context.now) {
                    let steps = steps_for(self.jobs[self.current_idx].kind);
                    apply_sequence_step(context, running, steps[0]);
                    self.phase = Phase::RunningStep {
                        step_idx: 0,
                        until: Deadline::after_millis(context.now, step_duration_ms(steps[0])),
                    };
                }
                false
            }
            Phase::RunningStep { step_idx, until } => {
                if !until.is_expired(context.now) {
                    return false;
                }
                let steps = steps_for(self.jobs[self.current_idx].kind);
                let next_idx = step_idx + 1;
                if next_idx < steps.len() {
                    let step = steps[next_idx];
                    apply_sequence_step(context, running, step);
                    self.phase = Phase::RunningStep {
                        step_idx: next_idx,
                        until: Deadline::after_millis(context.now, step_duration_ms(step)),
                    };
                    return false;
                }
                self.finish_current_job(context, VideoStopReason::UserStopped);
                self.advance_or_done(context, running)
            }
        }
    }

    fn observe_live_camera_fps(&mut self, running: &RunningCamera) {
        let status = running.handle().status();
        let active_facing = status.lens.active.as_ref().map(|a| a.facing);
        let CameraState::Streaming { stream } = status.state else {
            return;
        };
        let fps = stream.stream.frame_rate.frames_per_second();
        match active_facing {
            Some(LensFacing::Front) => {
                self.metrics.saw_front_facing = true;
                self.metrics.front_fps_actual = Some(fps);
            }
            Some(LensFacing::Back) if self.metrics.saw_front_facing => {
                self.metrics.back_restored_fps = Some(fps);
            }
            _ => {}
        }
    }

    fn begin_current_job(
        &mut self,
        context: &mut ScenarioContext<'_>,
        running: &RunningCamera,
        render_obs: Option<&RenderStatus>,
    ) -> bool {
        let job = self.jobs[self.current_idx].clone();
        if let Err(err) = self.recorder.reset_to_idle() {
            self.report.violations.push(format!("reset_to_idle: {err}"));
            return true;
        }
        publish_lens_and_framing(
            context,
            running,
            LensFacing::Back,
            1.0,
            ZoomGesture::Discrete,
            StandbyDemand::NotNeeded,
        );
        self.recorder.set_ois_mode(OisCompensationMode::HybridWithOis);
        self.recorder.set_lock_camera(job.lock_camera);

        let vf_diag = render_obs.and_then(|s| s.backend.viewfinder.as_ref());
        let cam_status = running.handle().status();
        self.metrics = ClipMetricsTracker {
            baseline_composed: vf_diag.map_or(0, |vf| vf.video_probe.frames_composed),
            baseline_leaked: context.camera.raw_stream().counters().leaked_leases,
            baseline_promotions: cam_status.lens.standby.counters.promotions,
            baseline_held_transition: vf_diag.map_or(0, |vf| vf.video_probe.held_transition_frames),
            baseline_front_upsample: vf_diag.map_or(0, |vf| vf.video_probe.front_doubled_frames),
            baseline_locked_rejections: cam_status.lens.counters.lens_locked_rejections,
            front_fps_actual: None,
            back_restored_fps: None,
            saw_front_facing: false,
        };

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
            self.report.violations.push(msg.clone());
            self.clips
                .push(failed_clip_entry(&job, 0, 0, 0, 0, 0, 0, &self.metrics, msg));
            return true;
        }
        context.emit_stage("lens_flip_clip_started", stage_fields([("clip", job.label.into())]));
        self.phase = Phase::WaitingFirstFrame {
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
                let (after_composed, after_held, after_upsample) = match context.gpu.render.observe() {
                    RenderObservation::Live { status, .. } => {
                        status.backend.viewfinder.as_ref().map_or((0, 0, 0), |vf| {
                            (
                                vf.video_probe.frames_composed,
                                vf.video_probe.held_transition_frames,
                                vf.video_probe.front_doubled_frames,
                            )
                        })
                    }
                    RenderObservation::Unavailable { .. } => (0, 0, 0),
                };
                let cam_status = context.camera.running().ok().map(|r| r.handle().status());
                let counters = SavedClipCounters {
                    frames_composed: after_composed.saturating_sub(self.metrics.baseline_composed),
                    promotions: cam_status.as_ref().map_or(0, |s| {
                        s.lens
                            .standby
                            .counters
                            .promotions
                            .saturating_sub(self.metrics.baseline_promotions)
                    }),
                    held_delta: after_held.saturating_sub(self.metrics.baseline_held_transition),
                    upsample_delta: after_upsample.saturating_sub(self.metrics.baseline_front_upsample),
                    lock_rej: cam_status.as_ref().map_or(0, |s| {
                        s.lens
                            .counters
                            .lens_locked_rejections
                            .saturating_sub(self.metrics.baseline_locked_rejections)
                    }),
                    leaked_delta: context
                        .camera
                        .raw_stream()
                        .counters()
                        .leaked_leases
                        .saturating_sub(self.metrics.baseline_leaked),
                    rear_locked_after_stop: cam_status.as_ref().is_some_and(|s| s.lens.rear_lens_locked),
                };
                match outcome {
                    VideoStopOutcome::Saved(saved) | VideoStopOutcome::SavedWithReason { saved, .. } => {
                        let entry = evaluate_saved_clip(job, saved, &self.metrics, &counters, &mut self.report);
                        self.clips.push(entry);
                    }
                    VideoStopOutcome::Failed(why) => {
                        let msg = format!("{}: {why:?}", job.label);
                        self.report.violations.push(msg.clone());
                        self.clips.push(failed_clip_entry(
                            job,
                            counters.frames_composed,
                            counters.promotions,
                            counters.held_delta,
                            counters.upsample_delta,
                            counters.lock_rej,
                            counters.leaked_delta,
                            &self.metrics,
                            msg,
                        ));
                    }
                }
            }
            Err(err) => {
                self.report
                    .violations
                    .push(format!("{}: stop_and_finalize: {err}", job.label));
            }
        }
    }

    fn advance_or_done(&mut self, context: &ScenarioContext<'_>, running: &RunningCamera) -> bool {
        if self.current_idx + 1 >= self.jobs.len() {
            self.finished = true;
            return true;
        }
        self.current_idx += 1;
        publish_lens_and_framing(
            context,
            running,
            LensFacing::Back,
            1.0,
            ZoomGesture::Discrete,
            StandbyDemand::NotNeeded,
        );
        let Some(_viewfinder) = self.viewfinder.take() else {
            return true;
        };
        match start_vf_4x3_60(context, running, &self.vf_base_step, self.vf_timing) {
            Ok(session) => {
                self.viewfinder = Some(session);
                self.phase = Phase::PreparingViewfinder;
                false
            }
            Err(msg) => {
                self.report.violations.push(msg);
                self.finished = true;
                true
            }
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn failed_clip_entry(
    job: &FlipClipJob,
    frames_composed: u64,
    warm_promotions: u64,
    held_transition_frames: u64,
    front_doubled_frames: u64,
    lens_locked_rejections: u64,
    leaked_leases_delta: u64,
    metrics: &ClipMetricsTracker,
    msg: String,
) -> FlipClipEntry {
    FlipClipEntry {
        label: job.label,
        lock_camera: lock_tag(job.lock_camera),
        encoded_video_frames: 0,
        frames_composed,
        warm_promotions,
        held_transition_frames,
        front_doubled_frames,
        lens_locked_rejections,
        front_fps_actual: metrics.front_fps_actual,
        back_restored_fps: metrics.back_restored_fps,
        saw_front_facing: metrics.saw_front_facing,
        cpu_video_frame_copies: 0,
        leaked_leases_delta,
        file_size_bytes: 0,
        file_path: job.output_path.clone(),
        error: Some(msg),
    }
}

/// Дренирует события движка во время записи и ловит только фатальные сбои или отказ конфигурации
/// (переход back↔front через `Opening`/`Configured` здесь штатный).
fn poll_engine_fatal(running: &RunningCamera) -> Option<String> {
    let status = running.handle().status();
    if let Some(failure) = fatal_failure(&status) {
        return Some(failure.describe());
    }
    for event in running.handle().drain_events(usize::MAX) {
        if let CameraEvent::StreamConfigurationFailed { failure, .. } = event {
            return Some(format!("ошибка конфигурации потока при смене камеры: {failure}"));
        }
    }
    None
}
