//! Интеграционный дымовой сценарий `video` (`11-video-settings-ui.md`): поповер `4K·60`, запись с паузой, фото и
//! зумом, проход по `Settings → Video ›`, `LOG + View Assist + WAV .mov`, переворот на фронталку в записи,
//! `Dual-Cam` PiP и замер `ui_gpu_time` / `VVL` на живом устройстве.
//!
//! Сценарий — только исполнитель: каждый шаг (`video_ui_smoke_steps*.rs`) сам считает свой вердикт по
//! НАБЛЮДАЕМОМУ состоянию (экран, движок камеры, видеопуть рендера, журнал файлов). Здесь шаги ставятся в
//! очередь, команды шагов вкладываются в экран, а итог собирается в отчёт. Шаг, не доказанный наблюдением, в
//! отчёте не появляется как «пройден»: он записывается как проваленный вместе с причиной.

use std::time::{Duration, Instant};

use camera_screen::CameraPresence;
use render_loop::ui_overlay::UiOverlayDiagnostics;
use shell_contract::clock::MonotonicNanos;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};

use super::engine_watch::fatal_failure;
use super::glass_report::OverlayWindow;
use super::video_render_integrity::RenderRecordingIntegrity;
use super::video_ui_smoke_clips::ClipRecord;
use super::video_ui_smoke_obs::{ProbeObs, ScreenSlice, TickObs, video_ui_of};
use super::video_ui_smoke_report::{ValidationOutcome, VideoUiSmokeReport, VideoUiStepRecord, evaluate_video_ui_smoke};
use super::video_ui_smoke_steps::{Cmds, Poll, STAGE_TIMEOUT, SmokeStep};
use super::video_ui_smoke_steps_record::{DualCamPip, FrontFlipRecord, RecordLogWavMov, RecordSdrPauseStill};
use super::video_ui_smoke_steps_settings::{EnterVideoMode, FormatPopover, SettingsVideoPass};
use super::zoom_views::{EngineView, screen_shows_live_picture_of};
use crate::camera_presentation::CameraPresentationObservation;
use crate::camera_screen_input::{InputDelivery, ScreenInputInjector};
use crate::camera_screen_service::CameraScreenPolicy;
use crate::clock_offset::monotonic_now;
use crate::gpu_services::RenderObservation;
use crate::scenario::observing::{
    ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, stage_fields,
};
use crate::scenario::render_metrics::{ValidationReportPart, Verdict};

const READY_TIMEOUT: Duration = Duration::from_secs(12);
/// Пауза после первого живого кадра: UI успокаивается, замер UI-бюджета стартует с чистого листа.
const SETTLE_BEFORE_STEPS: Duration = Duration::from_millis(500);
/// Шагов в сценарии (по числу шагов [`build_steps`]).
const TOTAL_STEPS: usize = 7;

/// Очередь шагов сценария в порядке исполнения.
fn build_steps() -> Vec<Box<dyn SmokeStep>> {
    vec![
        Box::new(EnterVideoMode::new()),
        Box::new(FormatPopover::new()),
        Box::new(RecordSdrPauseStill::new()),
        Box::new(SettingsVideoPass::new()),
        Box::new(RecordLogWavMov::new()),
        Box::new(FrontFlipRecord::new()),
        Box::new(DualCamPip::new()),
    ]
}

enum Phase {
    Preparing {
        started_at: Instant,
    },
    Settling {
        since: Instant,
    },
    /// Идёт шаг `index`; `stage` и `stage_since` — текущая стадия шага и когда она началась (для таймаута).
    Running {
        index: usize,
        stage: String,
        stage_since: Instant,
        step_started: Instant,
    },
}

struct RunState {
    injector: ScreenInputInjector,
    phase: Phase,
    steps: Vec<Box<dyn SmokeStep>>,
    overlay_before: Option<UiOverlayDiagnostics>,
    baseline_videos: usize,
    baseline_stills: usize,
    input_refusals: u64,
    records: Vec<VideoUiStepRecord>,
    clips: Vec<ClipRecord>,
}

impl RunState {
    fn note_delivery(&mut self, delivery: InputDelivery) {
        if delivery != InputDelivery::Queued {
            self.input_refusals += 1;
        }
    }

    /// Вкладывает команды шага: действия экрана и образцы касания (доли поверхности -> пиксели).
    fn deliver(&mut self, cmds: Cmds, obs: &TickObs) -> Result<(), String> {
        for action in cmds.actions {
            let delivery = self.injector.inject(action);
            self.note_delivery(delivery);
        }
        for (phase, (x_fraction, y_fraction)) in cmds.touches {
            let Some(surface) = obs.surface else {
                return Err("размер поверхности неизвестен: некуда положить палец".to_owned());
            };
            let sample = touch_sample(
                phase,
                (x_fraction, y_fraction),
                surface.width_px,
                surface.height_px,
                obs.ts,
            );
            let delivery = self.injector.inject_touch(sample);
            self.note_delivery(delivery);
        }
        Ok(())
    }
}

/// Образец касания пальца 0 в пикселях поверхности по долям экрана.
fn touch_sample(
    phase: TouchPhase,
    fraction: (f64, f64),
    width_px: u32,
    height_px: u32,
    at: MonotonicNanos,
) -> TouchSample {
    TouchSample {
        pointer: PointerId::new(0),
        phase,
        position: SurfacePoint {
            x_px: (fraction.0 * f64::from(width_px)) as f32,
            y_px: (fraction.1 * f64::from(height_px)) as f32,
        },
        time: at,
    }
}

#[derive(Default)]
pub struct VideoUiSmokeScenario {
    run: Option<RunState>,
}

impl VideoUiSmokeScenario {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ObservingScenario for VideoUiSmokeScenario {
    fn name(&self) -> &'static str {
        "video"
    }

    fn camera_screen_policy(&self) -> CameraScreenPolicy {
        CameraScreenPolicy::KeepRunning
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        if let Err(unavailable) = context.camera.running() {
            return ScenarioStep::Finished(failed(unavailable.to_string()));
        }
        let Some(injector) = context.camera_screen.input_injector() else {
            return ScenarioStep::Finished(failed(format!(
                "экран камеры не установлен ({:?})",
                context.camera_screen.status()
            )));
        };
        let (baseline_videos, baseline_stills) = context.camera_screen.recorded_video_media();
        context.emit_stage("started", stage_fields([("steps", TOTAL_STEPS.into())]));
        self.run = Some(RunState {
            injector,
            phase: Phase::Preparing {
                started_at: context.now,
            },
            steps: build_steps(),
            overlay_before: None,
            baseline_videos: baseline_videos.len(),
            baseline_stills: baseline_stills.len(),
            input_refusals: 0,
            records: Vec::with_capacity(TOTAL_STEPS),
            clips: Vec::new(),
        });
        ScenarioStep::Continue
    }

    fn on_event(&mut self, _event: ObservedEvent, _context: &mut ScenarioContext<'_>) -> ScenarioStep {
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        let Ok(running) = context.camera.running() else {
            return ScenarioStep::Continue;
        };
        let status = running.handle().status();
        if let Some(failure) = fatal_failure(&status) {
            return self.finish(context, Some(failure.describe()));
        }
        let Some(report) = context.camera_screen.report() else {
            if matches!(run.phase, Phase::Preparing { started_at } if context.now.duration_since(started_at) > READY_TIMEOUT)
            {
                return self.finish(context, Some("экран камеры не нарисовал первый кадр".to_owned()));
            }
            return ScenarioStep::Continue;
        };
        let engine = EngineView::of(&status);
        let shows_live = match (context.gpu.observe_camera_presentation(), engine.active.as_ref()) {
            (CameraPresentationObservation::Live(pres), Some(active)) => pres
                .viewfinder
                .as_ref()
                .is_some_and(|vf| screen_shows_live_picture_of(&vf.continuity.recent_frames, &active.camera)),
            _ => false,
        };
        let ts = match monotonic_now() {
            Ok(ts) => ts,
            Err(error) => return self.finish(context, Some(format!("часы CLOCK_MONOTONIC: {error}"))),
        };
        let (all_videos, all_stills) = context.camera_screen.recorded_video_media();
        let obs = TickObs {
            screen: ScreenSlice::of(&report),
            ui: video_ui_of(&report),
            sessions_configured: status.counters.sessions_configured,
            stream_fps: status
                .configured
                .as_ref()
                .map(|configured| configured.stream.frame_rate.frames_per_second()),
            engine_facing: engine.active.as_ref().map(|active| active.facing),
            engine,
            probe: ProbeObs::from_render(&context.gpu.render.observe()),
            clip_uris: all_videos.into_iter().skip(run.baseline_videos).collect(),
            still_uris: all_stills.into_iter().skip(run.baseline_stills).collect(),
            shows_live,
            surface: context.display.surface_size(),
            now: context.now,
            ts,
        };
        match drive(run, &obs, context) {
            Drive::Continue => ScenarioStep::Continue,
            Drive::Finished(early_error) => self.finish(context, early_error),
        }
    }
}

enum Drive {
    Continue,
    /// Сценарий закончен: `None` — все шаги пройдены, `Some` — причина провала.
    Finished(Option<String>),
}

/// Один тик машины шагов: подготовка, успокоение, затем опрос текущего шага.
fn drive(run: &mut RunState, obs: &TickObs, context: &mut ScenarioContext<'_>) -> Drive {
    let now = obs.now;
    match &run.phase {
        Phase::Preparing { .. } => {
            if obs.screen.presence == CameraPresence::Live && obs.shows_live {
                run.phase = Phase::Settling { since: now };
            }
            return Drive::Continue;
        }
        Phase::Settling { since } => {
            if now.duration_since(*since) >= SETTLE_BEFORE_STEPS {
                if let RenderObservation::Live { status, .. } = context.gpu.render.observe()
                    && let Some(vf) = &status.backend.viewfinder
                {
                    run.overlay_before = Some(vf.ui_overlay.clone());
                }
                context.emit_stage("video_ready", stage_fields([]));
                context.emit_stage(run.steps[0].name(), stage_fields([]));
                run.phase = Phase::Running {
                    index: 0,
                    stage: run.steps[0].stage(),
                    stage_since: now,
                    step_started: now,
                };
            }
            return Drive::Continue;
        }
        Phase::Running { .. } => {}
    }
    let Phase::Running {
        index,
        stage,
        stage_since,
        step_started,
    } = &run.phase
    else {
        return Drive::Continue;
    };
    let (index, stage, stage_since, step_started) = (*index, stage.clone(), *stage_since, *step_started);
    let mut cmds = Cmds::default();
    let poll = run.steps[index].poll(obs, &mut cmds);
    let (name, stage_now) = (run.steps[index].name(), run.steps[index].stage());
    if let Err(reason) = run.deliver(cmds, obs) {
        return Drive::Finished(Some(format!("шаг {name}: {reason}")));
    }
    let duration_ms = u64::try_from(now.saturating_duration_since(step_started).as_millis()).unwrap_or(u64::MAX);
    match poll {
        Poll::Fail(reason) => {
            run.records.push(VideoUiStepRecord {
                name,
                passed: false,
                duration_ms,
                detail: reason.clone(),
            });
            Drive::Finished(Some(format!("шаг {name} провален: {reason}")))
        }
        Poll::Done(detail) => {
            run.clips.extend(run.steps[index].clips());
            run.records.push(VideoUiStepRecord {
                name,
                passed: true,
                duration_ms,
                detail,
            });
            let next = index + 1;
            if next >= run.steps.len() {
                return Drive::Finished(None);
            }
            context.emit_stage(run.steps[next].name(), stage_fields([]));
            run.phase = Phase::Running {
                index: next,
                stage: run.steps[next].stage(),
                stage_since: now,
                step_started: now,
            };
            Drive::Continue
        }
        Poll::Wait => {
            // Таймер стадии: смена стадии шага его сбрасывает, зависание на одной стадии — провал.
            if stage_now != stage {
                run.phase = Phase::Running {
                    index,
                    stage: stage_now,
                    stage_since: now,
                    step_started,
                };
            } else if now.saturating_duration_since(stage_since) > STAGE_TIMEOUT {
                let reason = format!("таймаут {STAGE_TIMEOUT:?} на стадии «{stage_now}»");
                run.records.push(VideoUiStepRecord {
                    name,
                    passed: false,
                    duration_ms,
                    detail: reason.clone(),
                });
                return Drive::Finished(Some(format!("шаг {name} провален: {reason}")));
            }
            Drive::Continue
        }
    }
}

impl VideoUiSmokeScenario {
    fn finish(&mut self, context: &mut ScenarioContext<'_>, early_error: Option<String>) -> ScenarioStep {
        let Some(run) = self.run.take() else {
            return ScenarioStep::Finished(failed("внутреннее состояние сценария video отсутствует"));
        };
        let render_obs = context.gpu.render.observe();
        let render_integrity = match &render_obs {
            RenderObservation::Live { status, .. } => status
                .backend
                .viewfinder
                .as_ref()
                .map(|vf| RenderRecordingIntegrity::of(&vf.video_probe))
                .unwrap_or_default(),
            RenderObservation::Unavailable { .. } => RenderRecordingIntegrity::default(),
        };
        let (overlay_after, validation) = match &render_obs {
            RenderObservation::Live { status, validation } => (
                status
                    .backend
                    .viewfinder
                    .as_ref()
                    .map(|vf| vf.ui_overlay.clone())
                    .unwrap_or_default(),
                ValidationReportPart::of(status, *validation),
            ),
            RenderObservation::Unavailable { .. } => (
                UiOverlayDiagnostics::default(),
                ValidationReportPart {
                    mode: crate::gpu_services::ValidationState::Disabled,
                    errors: 0,
                    warnings: 0,
                    known_deviations: Default::default(),
                },
            ),
        };
        let overlay = match run.overlay_before {
            Some(before) => OverlayWindow::between(&before, &overlay_after),
            None => OverlayWindow::between(&UiOverlayDiagnostics::default(), &overlay_after),
        };
        let (all_videos, all_stills) = context.camera_screen.recorded_video_media();
        let recorded_uris = all_videos.into_iter().skip(run.baseline_videos).collect();
        let still_uris = all_stills.into_iter().skip(run.baseline_stills).collect();
        let mut violations = Vec::new();
        if let Some(err) = early_error {
            violations.push(err);
        }
        let evaluated = evaluate_video_ui_smoke(VideoUiSmokeReport {
            kind: "video",
            steps_passed: run.records.iter().filter(|step| step.passed).count(),
            steps_total: TOTAL_STEPS,
            steps: run.records,
            overlay_frames_drawn: overlay.frames_drawn,
            overlay_frames_failed: overlay.frames_failed,
            overlay_source_failures: overlay.source_failures,
            overlay_limit_overflows: overlay.limit_overflows,
            ui_gpu_time_p95_ms: overlay.gpu_time.map(|g| g.p95_ms),
            validation,
            validation_outcome: ValidationOutcome::NotApplicable,
            input_refusals: run.input_refusals,
            recorded_uris,
            still_uris,
            clips: run.clips,
            render_integrity,
            violations,
        });
        let verdict = Verdict::new(evaluated.clone(), evaluated.violations);
        ScenarioStep::Finished(verdict.into_outcome())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_has_exactly_the_announced_steps_in_the_documented_order() {
        let names: Vec<&str> = build_steps().iter().map(|step| step.name()).collect();
        assert_eq!(
            names,
            [
                "enter_video_mode",
                "format_popover_4k60",
                "record_sdr_pause_still_zoom",
                "settings_video_log_wav",
                "record_log_wav_mov",
                "front_flip_record_60",
                "dual_cam_pip_record",
            ]
        );
        assert_eq!(names.len(), TOTAL_STEPS);
    }

    #[test]
    fn touch_fractions_become_surface_pixels() {
        let sample = touch_sample(
            TouchPhase::Moved,
            (0.25, 0.5),
            1080,
            2400,
            MonotonicNanos::from_nanos(7),
        );
        assert_eq!(sample.phase, TouchPhase::Moved);
        assert_eq!(sample.position.x_px, 270.0);
        assert_eq!(sample.position.y_px, 1200.0);
        assert_eq!(sample.time, MonotonicNanos::from_nanos(7));
    }
}
