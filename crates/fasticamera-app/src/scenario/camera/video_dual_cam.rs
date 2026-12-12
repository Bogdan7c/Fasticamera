//! Сценарий приёмки сессии 09 (`video-dual-cam`) на реальном устройстве (`CPH2447`):
//!
//! 1. **Клип 1 (`4K@30`, `Card3x4` `3:4` как iOS, `AsSensor`):**
//!    * одновременный поток `rear@30 + front@30 (2304×1728 RAW10)`, standby отключён;
//!    * живое перемещение PiP (правый верх -> левый низ), масштаб (`30% -> 42%`), свап (`FrontInPip ↔ RearInPip`);
//!    * холодное переключение `1× ↔ 0.6×` задней камеры с мягким размытием удерживаемого фона,
//!      при этом фронталка продолжает безостановочно стримить (внутри клипа её не переоткрывают).
//! 2. **Клип 2 (`1080p@24`, `MatchFrame` `9:16`, `FrontMirror::LikePreview`, `24%`):** фронталка переоткрывается на `24 fps`
//!    (точный `[24, 24]`, один раз между клипами);
//!    * запись в 1 синхронный файл на `24 fps` (Dual-Cam — только 24/30, решение владельца 09.12.2026): кадры
//!      задней и фронталки в парах (`pairing.pairs > 0`), без ведения фронталкой и без замирания карточки;
//!    * проверка полного освобождения обоих пулов RAW (`primary_leaked_leases == 0`, `secondary_leaked_leases == 0`,
//!      `secondary_leases_leaked_on_teardown == 0`) и `VVL = 0/0` в `debug`.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::dual_cam::DualCamPhase;
use camera_contract::ids::{LensFacing, LensRole};
use camera_contract::zoom::{StandbyDemand, ZoomGesture};
use camera_core::{CameraEvent, CameraState};
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::VideoProbeChainMode;
use settings_contract::LockCameraSetting;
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
use super::video_dual_cam_plan::{
    ClipMetricsTracker, DualCamClipEntry, DualCamClipJob, GpuTimingSummary, SavedClipCounters, VideoDualCamReport,
    apply_sequence_step, build_jobs, dual_cam_diag_of, evaluate_saved_clip, expected_front_opens, failed_clip_entry,
    gpu_timing_summary_of, pairing_delta, step_duration_ms, steps_for,
};
use super::video_lens_flip_plan::{publish_lens_and_framing, start_vf_4x3_60};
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
const DUAL_CAM_START_TIMEOUT_MS: u64 = 8_000;
const DUAL_CAM_STOP_TIMEOUT_MS: u64 = 4_000;
const WARMUP_TIMEOUT_MS: u64 = 8_000;

pub struct VideoDualCamScenario {
    run: Option<VideoDualCamRun>,
}

impl Default for VideoDualCamScenario {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDualCamScenario {
    pub fn new() -> Self {
        Self { run: None }
    }
}

enum Phase {
    WaitingAudioPermission { deadline: Deadline },
    PreparingViewfinder,
    WaitingDualCamStreaming { deadline: Deadline },
    WaitingFirstFrame { timeout: Deadline },
    RunningStep { step_idx: usize, until: Deadline },
    StoppingDualCam { deadline: Deadline },
}

struct VideoDualCamRun {
    recorder: ProductVideoRecorder,
    vf_base_step: ResolvedStep,
    vf_timing: SessionTiming,
    viewfinder: Option<ViewfinderSession>,
    jobs: Vec<DualCamClipJob>,
    current_idx: usize,
    metrics: ClipMetricsTracker,
    clips: Vec<DualCamClipEntry>,
    phase: Phase,
    report: VideoDualCamReport,
    finished: bool,
}

impl ObservingScenario for VideoDualCamScenario {
    fn name(&self) -> &'static str {
        "video-dual-cam"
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
        .with_video_pool_plan(context.camera.video_pool_plan())
        .with_video_pool_demand_control(context.camera.raw_stream().video_pool_demand_control())
        .with_lock_camera(LockCameraSetting::Off);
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

        self.run = Some(VideoDualCamRun {
            recorder,
            vf_base_step,
            vf_timing,
            viewfinder,
            jobs: build_jobs(),
            current_idx: 0,
            metrics: ClipMetricsTracker::zero(),
            clips: Vec::new(),
            phase,
            report: VideoDualCamReport {
                kind: "video-dual-cam",
                ..VideoDualCamReport::default()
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

impl VideoDualCamScenario {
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
            let _ = run.recorder.disable_dual_cam();
        }
        if let Ok(running) = context.camera.running() {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
            run.report.dual_cam_open_count = running.handle().status().dual_cam.open_count;
        }
        release_scenario_pool_demand(context);

        let mut report = run.report;
        let primary_counters = context.camera.raw_stream().counters();
        report.primary_leaked_leases = primary_counters.leaked_leases;
        report.primary_frames_leaked = primary_counters.frames_leaked;
        if primary_counters.leaked_leases > 0 || primary_counters.frames_leaked > 0 {
            report.violations.push(format!(
                "утечка лизингов primary RAW: leaked_leases={}, frames_leaked={}",
                primary_counters.leaked_leases, primary_counters.frames_leaked
            ));
        }

        let secondary_counters = context.camera.secondary_raw_stream().counters();
        report.secondary_leaked_leases = secondary_counters.leaked_leases;
        report.secondary_frames_leaked = secondary_counters.frames_leaked;
        if secondary_counters.leaked_leases > 0 || secondary_counters.frames_leaked > 0 {
            report.violations.push(format!(
                "утечка лизингов secondary RAW: leaked_leases={}, frames_leaked={}",
                secondary_counters.leaked_leases, secondary_counters.frames_leaked
            ));
        }

        if let RenderObservation::Live { status, validation } = context.gpu.render.observe() {
            let dual = dual_cam_diag_of(Some(&status));
            report.secondary_frames_imported = dual.secondary_frames_imported;
            report.secondary_frames_rendered = dual.secondary_frames_rendered;
            report.secondary_reused_ticks = dual.secondary_reused_ticks;
            report.secondary_lut_bakes = dual.secondary_lut_bakes;
            report.secondary_isp_gpu_us_last = dual.secondary_isp_gpu_us_last;
            report.pip_frames_composed_display = dual.pip_frames_composed_display;
            report.pip_frames_composed_encoder = dual.pip_frames_composed_encoder;
            report.pairing = dual.pairing;
            report.secondary_leases_leaked_on_teardown = dual.secondary_leases_leaked_on_teardown;
            report.cpu_video_frame_copies += dual.cpu_video_frame_copies;

            if dual.secondary_leases_leaked_on_teardown > 0 {
                report.violations.push(format!(
                    "вторичные лизинги утекли при выключении рендера: {}",
                    dual.secondary_leases_leaked_on_teardown
                ));
            }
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

        // Фронталка открывается один раз и переоткрывается только при смене частоты файла между клипами
        // (точный `[fps, fps]`); холодная смена задней камеры внутри клипа её не переоткрывает.
        let expected_opens = expected_front_opens(&run.jobs);
        if report.dual_cam_open_count != expected_opens {
            report.violations.push(format!(
                "dual_cam_open_count={}, ожидалось {expected_opens} (холодная смена задней не должна переоткрывать фронт; только смена частоты файла между клипами)",
                report.dual_cam_open_count
            ));
        }

        report.clips_total = run.clips.len();
        report.clips_passed = run.clips.iter().filter(|e| e.error.is_none()).count();
        report.clips_failed = report.clips_total.saturating_sub(report.clips_passed);
        report.clips_summary = run
            .clips
            .iter()
            .map(|c| {
                format!(
                    "{}:frames={}:pip={}:sec={}:reused={}:uw={}:bytes={}",
                    c.label,
                    c.encoded_video_frames,
                    c.pip_frames_composed_encoder_delta,
                    c.secondary_frames_rendered_delta,
                    c.secondary_reused_ticks_delta,
                    c.saw_ultrawide_during_dual_cam,
                    c.file_size_bytes
                )
            })
            .collect();
        let items: Vec<_> = run.clips.iter().filter_map(|e| serde_json::to_value(e).ok()).collect();
        if !items.is_empty() {
            emit_details(context, "detail_video_dual_cam_clips", items);
        }
        report.clips = run.clips;
        let violations = report.violations.clone();
        let summary = serde_json::to_value(&report)
            .unwrap_or_else(|err| serde_json::json!({ "serialize_error": err.to_string() }));
        ScenarioStep::Finished(finish_within_budget(context, summary, violations))
    }
}

impl VideoDualCamRun {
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
                SessionTick::BecameLive(_) | SessionTick::Live(_) => {
                    let job = &self.jobs[self.current_idx];
                    if let Err(err) = self.recorder.enable_dual_cam_at(
                        job.initial_pip,
                        job.initial_mirror_front_in_output,
                        job.profile.capture_fps,
                    ) {
                        self.report.violations.push(err);
                        return true;
                    }
                    self.phase = Phase::WaitingDualCamStreaming {
                        deadline: Deadline::after_millis(context.now, DUAL_CAM_START_TIMEOUT_MS),
                    };
                    return false;
                }
            }
        } else if let Some(fatal_msg) = poll_engine_fatal(running) {
            self.report.violations.push(fatal_msg);
            if !matches!(
                self.phase,
                Phase::WaitingDualCamStreaming { .. } | Phase::StoppingDualCam { .. }
            ) {
                self.finish_current_job(context, VideoStopReason::UserStopped);
            }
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

        self.observe_rear_lens(running);

        match self.phase {
            Phase::WaitingAudioPermission { .. } | Phase::PreparingViewfinder => false,
            Phase::WaitingDualCamStreaming { deadline } => {
                let dual = running.handle().status().dual_cam;
                if dual.phase == DualCamPhase::Failed {
                    self.report
                        .violations
                        .push(format!("вторичная камера Dual-Cam упала: {:?}", dual.failure_reason));
                    return true;
                }
                // Ждём только вторую КАМЕРУ: композицию в рендере включает взвод записи (`begin_current_job`), до него
                // кадры фронталки рендер не берёт. Что они дошли до кадров файла, проверяют счётчики клипа.
                if dual.phase == DualCamPhase::Streaming {
                    return self.begin_current_job(context, running, render_obs.as_deref());
                }
                if deadline.is_expired(context.now) {
                    self.report
                        .violations
                        .push(format!("таймаут запуска Dual-Cam (phase={:?})", dual.phase));
                    return true;
                }
                false
            }
            Phase::WaitingFirstFrame { timeout } => {
                let current_composed = render_obs
                    .as_deref()
                    .and_then(|s| s.backend.viewfinder.as_ref())
                    .map_or(self.metrics.baseline_composed, |vf| vf.video_probe.frames_composed);
                if current_composed > self.metrics.baseline_composed || timeout.is_expired(context.now) {
                    let steps = steps_for(self.jobs[self.current_idx].kind);
                    apply_sequence_step(
                        context,
                        running,
                        &self.recorder,
                        &mut self.metrics,
                        render_obs.as_deref(),
                        steps[0],
                        &mut self.report.violations,
                    );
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
                    apply_sequence_step(
                        context,
                        running,
                        &self.recorder,
                        &mut self.metrics,
                        render_obs.as_deref(),
                        step,
                        &mut self.report.violations,
                    );
                    self.phase = Phase::RunningStep {
                        step_idx: next_idx,
                        until: Deadline::after_millis(context.now, step_duration_ms(step)),
                    };
                    return false;
                }
                self.finish_current_job(context, VideoStopReason::UserStopped);
                self.advance_or_done(context, running)
            }
            Phase::StoppingDualCam { deadline } => {
                let phase = running.handle().status().dual_cam.phase;
                if phase == DualCamPhase::Inactive || deadline.is_expired(context.now) {
                    if phase != DualCamPhase::Inactive {
                        self.report
                            .violations
                            .push(format!("Dual-Cam не остановился до конца (phase={phase:?})"));
                    }
                    self.finished = true;
                    return true;
                }
                false
            }
        }
    }

    fn observe_rear_lens(&mut self, running: &RunningCamera) {
        let status = running.handle().status();
        if matches!(status.state, CameraState::Streaming { .. })
            && status
                .lens
                .active
                .as_ref()
                .is_some_and(|a| a.role == LensRole::UltraWide)
        {
            self.metrics.saw_ultrawide_during_dual_cam = true;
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
        // Начальная геометрия карточки уходит в СПЕЦИФИКАЦИЮ взвода записи (`start` ниже): рендер включает
        // композицию только по ней, живого `SetDualCam` до взвода нет.
        if let Err(err) = self.recorder.enable_dual_cam_at(
            job.initial_pip,
            job.initial_mirror_front_in_output,
            job.profile.capture_fps,
        ) {
            self.report.violations.push(format!("{}: {err}", job.label));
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
        self.recorder.set_lock_camera(LockCameraSetting::Off);

        let vf_diag = render_obs.and_then(|s| s.backend.viewfinder.as_ref());
        let dual_diag = dual_cam_diag_of(render_obs);
        let cam_status = running.handle().status();
        self.metrics = ClipMetricsTracker {
            baseline_composed: vf_diag.map_or(0, |vf| vf.video_probe.frames_composed),
            baseline_held_transition: vf_diag.map_or(0, |vf| vf.video_probe.held_transition_frames),
            baseline_promotions: cam_status.lens.standby.counters.promotions,
            baseline_pip_encoder: dual_diag.pip_frames_composed_encoder,
            baseline_secondary_rendered: dual_diag.secondary_frames_rendered,
            baseline_secondary_reused: dual_diag.secondary_reused_ticks,
            baseline_secondary_lut_bakes: dual_diag.secondary_lut_bakes,
            baseline_pairing: dual_diag.pairing,
            rear_switch_start_secondary_rendered: None,
            secondary_frames_during_rear_switch: 0,
            saw_ultrawide_during_dual_cam: false,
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
            let zero = SavedClipCounters {
                frames_composed: 0,
                held_delta: 0,
                promotions_delta: 0,
                pip_encoder_delta: 0,
                secondary_rendered_delta: 0,
                secondary_reused_delta: 0,
                secondary_lut_bakes_delta: 0,
                pairing_delta: render_loop::viewfinder::DualCamPairingDiagnostics::default(),
                gpu_timing: GpuTimingSummary::default(),
            };
            self.clips.push(failed_clip_entry(&job, &zero, &self.metrics, msg));
            return true;
        }
        context.emit_stage("dual_cam_clip_started", stage_fields([("clip", job.label.into())]));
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
                let render_status = match context.gpu.render.observe() {
                    RenderObservation::Live { status, .. } => Some(status),
                    RenderObservation::Unavailable { .. } => None,
                };
                let (after_composed, after_held) = render_status
                    .as_deref()
                    .and_then(|s| s.backend.viewfinder.as_ref())
                    .map_or((0, 0), |vf| {
                        (vf.video_probe.frames_composed, vf.video_probe.held_transition_frames)
                    });
                let dual_after = dual_cam_diag_of(render_status.as_deref());
                let cam_status = context.camera.running().ok().map(|r| r.handle().status());
                let counters = SavedClipCounters {
                    frames_composed: after_composed.saturating_sub(self.metrics.baseline_composed),
                    held_delta: after_held.saturating_sub(self.metrics.baseline_held_transition),
                    promotions_delta: cam_status.as_ref().map_or(0, |s| {
                        s.lens
                            .standby
                            .counters
                            .promotions
                            .saturating_sub(self.metrics.baseline_promotions)
                    }),
                    pip_encoder_delta: dual_after
                        .pip_frames_composed_encoder
                        .saturating_sub(self.metrics.baseline_pip_encoder),
                    secondary_rendered_delta: dual_after
                        .secondary_frames_rendered
                        .saturating_sub(self.metrics.baseline_secondary_rendered),
                    secondary_reused_delta: dual_after
                        .secondary_reused_ticks
                        .saturating_sub(self.metrics.baseline_secondary_reused),
                    secondary_lut_bakes_delta: dual_after
                        .secondary_lut_bakes
                        .saturating_sub(self.metrics.baseline_secondary_lut_bakes),
                    pairing_delta: pairing_delta(dual_after.pairing, self.metrics.baseline_pairing),
                    gpu_timing: gpu_timing_summary_of(render_status.as_deref()),
                };
                match outcome {
                    VideoStopOutcome::Saved(saved) | VideoStopOutcome::SavedWithReason { saved, .. } => {
                        let entry = evaluate_saved_clip(job, saved, &self.metrics, &counters, &mut self.report);
                        self.clips.push(entry);
                    }
                    VideoStopOutcome::Failed(why) => {
                        let msg = format!("{}: {why:?}", job.label);
                        self.report.violations.push(msg.clone());
                        self.clips.push(failed_clip_entry(job, &counters, &self.metrics, msg));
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

    fn advance_or_done(&mut self, context: &mut ScenarioContext<'_>, _running: &RunningCamera) -> bool {
        if self.current_idx + 1 >= self.jobs.len() {
            if let Err(err) = self.recorder.disable_dual_cam() {
                self.report.violations.push(err);
            }
            self.phase = Phase::StoppingDualCam {
                deadline: Deadline::after_millis(context.now, DUAL_CAM_STOP_TIMEOUT_MS),
            };
            return false;
        }
        self.current_idx += 1;
        let render_obs = match context.gpu.render.observe() {
            RenderObservation::Live { status, .. } => Some(status),
            RenderObservation::Unavailable { .. } => None,
        };
        if let Ok(running) = context.camera.running() {
            return self.begin_current_job(context, running, render_obs.as_deref());
        }
        true
    }
}

fn poll_engine_fatal(running: &RunningCamera) -> Option<String> {
    let status = running.handle().status();
    if let Some(failure) = fatal_failure(&status) {
        return Some(failure.describe());
    }
    for event in running.handle().drain_events(usize::MAX) {
        if let CameraEvent::StreamConfigurationFailed { failure, .. } = event {
            return Some(format!("ошибка конфигурации потока Dual-Cam: {failure}"));
        }
    }
    None
}
