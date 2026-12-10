//! Интеграционный дымовой сценарий `video` (`11-video-settings-ui.md`): поповер `4K·60`, запись с паузой, фото и
//! зумом, проход по `Settings → Video ›`, `LOG + View Assist + WAV .mov`, переворот на фронталку в записи,
//! `Dual-Cam` PiP и замер `ui_gpu_time` / `VVL` на живом устройстве.
//!
//! Сценарий — только исполнитель: каждый шаг (`video_ui_smoke_steps*.rs`) сам считает свой вердикт по
//! НАБЛЮДАЕМОМУ состоянию (экран, движок камеры, видеопуть рендера, журнал файлов). Здесь шаги ставятся в
//! очередь (исполнитель очереди — `video_ui_smoke_runner`, он же общий со сценарием `video-budget`), а итог
//! собирается в отчёт. Шаг, не доказанный наблюдением, в отчёте не появляется как «пройден»: он записывается как
//! проваленный вместе с причиной.

use render_loop::ui_overlay::UiOverlayDiagnostics;

use super::glass_report::OverlayWindow;
use super::video_render_integrity::RenderRecordingIntegrity;
use super::video_ui_smoke_report::{ValidationOutcome, VideoUiSmokeReport, evaluate_video_ui_smoke};
use super::video_ui_smoke_runner::{MeasureCapture, RunnerTick, StepRunner};
use super::video_ui_smoke_steps::SmokeStep;
use super::video_ui_smoke_steps_record::{DualCamPip, FrontFlipRecord, RecordLogWavMov, RecordSdrPauseStill};
use super::video_ui_smoke_steps_settings::{EnterVideoMode, FormatPopover, SettingsVideoPass};
use crate::camera_screen_service::CameraScreenPolicy;
use crate::gpu_services::RenderObservation;
use crate::scenario::observing::{ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed};
use crate::scenario::render_metrics::{ValidationReportPart, Verdict};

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

/// Состояние идущего прогона: исполнитель шагов и счётчики UI «до».
struct RunState {
    runner: StepRunner,
    overlay_before: Option<UiOverlayDiagnostics>,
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
        match StepRunner::start(context, build_steps(), MeasureCapture::Skip) {
            Ok(runner) => {
                self.run = Some(RunState {
                    runner,
                    overlay_before: None,
                });
                ScenarioStep::Continue
            }
            Err(reason) => ScenarioStep::Finished(failed(reason)),
        }
    }

    fn on_event(&mut self, _event: ObservedEvent, _context: &mut ScenarioContext<'_>) -> ScenarioStep {
        ScenarioStep::Continue
    }

    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        let overlay_before = &mut run.overlay_before;
        let tick = run.runner.tick(context, |context| {
            // Экран успокоился: фиксируем счётчики UI «до», от них считается окно UI за шаги.
            if let RenderObservation::Live { status, .. } = context.gpu.render.observe()
                && let Some(vf) = &status.backend.viewfinder
            {
                *overlay_before = Some(vf.ui_overlay.clone());
            }
        });
        match tick {
            RunnerTick::Continue => ScenarioStep::Continue,
            RunnerTick::Finished(early_error) => self.finish(context, early_error),
        }
    }
}

impl VideoUiSmokeScenario {
    fn finish(&mut self, context: &mut ScenarioContext<'_>, early_error: Option<String>) -> ScenarioStep {
        let Some(run) = self.run.take() else {
            return ScenarioStep::Finished(failed("внутреннее состояние сценария video отсутствует"));
        };
        let overlay_before = run.overlay_before;
        let outcome = run.runner.into_outcome();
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
        let overlay = match overlay_before {
            Some(before) => OverlayWindow::between(&before, &overlay_after),
            None => OverlayWindow::between(&UiOverlayDiagnostics::default(), &overlay_after),
        };
        let (all_videos, all_stills) = context.camera_screen.recorded_video_media();
        let recorded_uris = all_videos.into_iter().skip(outcome.baseline_videos).collect();
        let still_uris = all_stills.into_iter().skip(outcome.baseline_stills).collect();
        let mut violations = Vec::new();
        if let Some(err) = early_error {
            violations.push(err);
        }
        let evaluated = evaluate_video_ui_smoke(VideoUiSmokeReport {
            kind: "video",
            steps_passed: outcome.records.iter().filter(|step| step.passed).count(),
            steps_total: TOTAL_STEPS,
            steps: outcome.records,
            overlay_frames_drawn: overlay.frames_drawn,
            overlay_frames_failed: overlay.frames_failed,
            overlay_source_failures: overlay.source_failures,
            overlay_limit_overflows: overlay.limit_overflows,
            ui_gpu_time_p95_ms: overlay.gpu_time.map(|g| g.p95_ms),
            validation,
            validation_outcome: ValidationOutcome::NotApplicable,
            input_refusals: outcome.input_refusals,
            recorded_uris,
            still_uris,
            clips: outcome.clips,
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
}
