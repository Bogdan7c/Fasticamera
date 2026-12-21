//! Сценарий `video-budget`: постоянный инструмент замера видеопути через НАСТОЯЩИЙ экран `VIDEO`.
//!
//! Одна запись заданной длины идёт теми же нажатиями, что у владельца (вход в режим → формат → стабилизация →
//! `Record` → стоп), а отчёт говорит, сколько времени занимает каждая стадия и сколько кадров потеряно ИМЕННО за эту
//! запись. Частота файла по меткам времени пакетов считается на стороне ПК (`scripts/smoke_checks_video_budget.py`):
//! телефон не должен читать собственный файл.
//!
//! Сценарий ничего не чинит и не подстраивает видеопуть: это линейка. План лежит в одной JSON-строке параметра
//! запуска `video_budget_plan` (`camera.scenarios.video_budget`, формат — `video_budget_config`).
//!
//! # Архитектура
//! * очередь шагов исполняет общий `StepRunner` (как у сценария `video`);
//! * единственный шаг, который измеряет, — `BudgetRecord` (`video_budget_record`), итог он кладёт в
//!   `MeasurementSlot`; сценарий забирает его при сборке отчёта;
//! * отчёт и вердикт — чистые функции (`video_budget_report`, `video_budget_verdict`).
//!
//! # Режим RAW-сцены
//! Если действующее значение тумблера «RAW Scene» включено (закреп запуска `--raw-scene` сильнее выбора человека),
//! то же нажатие `Record` снимает СЦЕНУ, а не файл: прогон целиком ведёт `RawSceneRun` (`raw_scene`), отчёт имеет вид
//! `raw_scene`. Подготовка (режим, формат, стабилизация, `Dual-Cam`) у обоих режимов общая (`setup_steps`).

use render_loop::viewfinder::SuppressibleGpuWork;

use super::detail::emit_details;
use super::raw_scene::RawSceneRun;
use super::raw_scene_plan::{RunMode, choose_run_mode};
use super::video_budget_actions::ActionRules;
use super::video_budget_before_record::BeforeRecordingActions;
use super::video_budget_measurement::MeasurementSlot;
use super::video_budget_obs::MeasureObs;
use super::video_budget_record::{BudgetRecord, RecordSettings};
use super::video_budget_report::{ReportInput, build_report};
use super::video_budget_steps::{DualCamAim, PlanDualCam, PlanStabilization};
use super::video_budget_three_a::{DETAIL_STAGE, ThreeAReport};
use super::video_ui_smoke_runner::{MeasureCapture, RunnerTick, StepRunner};
use super::video_ui_smoke_steps::SmokeStep;
use super::video_ui_smoke_steps_settings::{EnterVideoMode, FormatPopover, FormatTarget};
use crate::camera_screen_service::CameraScreenPolicy;
use crate::power_measurement::ThermalSnapshot;
use crate::scenario::observing::{ObservedEvent, ObservingScenario, ScenarioContext, ScenarioStep, failed, judged};
use crate::video_budget_config::VideoBudgetPlan;

/// Имя шага выбора формата в отчёте.
const FORMAT_STEP_NAME: &str = "plan_format";

/// Шаги подготовки по плану (общие у записи видео и записи RAW-сцены): вход в режим, формат, стабилизация и
/// `Dual-Cam`, если просили. Порядок важен: запись нажимается только на взведённом пути под ВЕСЬ план.
pub(super) fn setup_steps(plan: &VideoBudgetPlan) -> Vec<Box<dyn SmokeStep>> {
    let format = FormatTarget {
        resolution: plan.resolution.to_contract(),
        fps: plan.fps.to_contract(),
        color: plan.color.to_contract(),
    };
    let mut steps: Vec<Box<dyn SmokeStep>> = vec![
        Box::new(EnterVideoMode::new()),
        Box::new(FormatPopover::for_target(FORMAT_STEP_NAME, format)),
        Box::new(PlanStabilization::new(plan.stabilization.to_contract())),
    ];
    if plan.dual_cam {
        steps.push(Box::new(PlanDualCam::new(DualCamAim::Enable)));
    }
    steps
}

/// Шаг «действия до записи» (`actions_before_recording`): после подготовки, перед записью. Пусто, если план таких
/// действий не просит. Общий у записи видео и записи RAW-сцены.
pub(super) fn before_recording_steps(plan: &VideoBudgetPlan, rules: ActionRules) -> Vec<Box<dyn SmokeStep>> {
    if plan.actions_before_recording.is_empty() {
        return Vec::new();
    }
    vec![Box::new(BeforeRecordingActions::new(
        &plan.actions_before_recording,
        rules,
        plan.before_recording_settle(),
    ))]
}

/// Шаг после записи: выключение `Dual-Cam`, если его включали.
pub(super) fn teardown_steps(plan: &VideoBudgetPlan) -> Vec<Box<dyn SmokeStep>> {
    if plan.dual_cam {
        vec![Box::new(PlanDualCam::new(DualCamAim::Disable))]
    } else {
        Vec::new()
    }
}

/// Очередь шагов по плану: подготовка, запись видео, завершение.
fn build_steps(plan: &VideoBudgetPlan, slot: &MeasurementSlot) -> Vec<Box<dyn SmokeStep>> {
    let mut steps = setup_steps(plan);
    steps.extend(before_recording_steps(plan, ActionRules::default()));
    steps.push(Box::new(BudgetRecord::new(RecordSettings::of(plan), slot.clone())));
    steps.extend(teardown_steps(plan));
    steps
}

/// Подавление показа экрана ИЗ КОНФИГА рендера делает экран «слепым»: он не получает кадров и нажатий, а значит,
/// ни войти в режим, ни нажать `Record` нельзя. Лучше сразу назвать причину, чем ждать таймаут «экран не нарисовал».
fn refuse_screen_suppressed_at_launch(measure: Option<&MeasureObs>) -> Result<(), String> {
    let Some(measure) = measure else {
        return Ok(());
    };
    let initial = measure.timing.switches.initial_gpu_work_suppression;
    if initial.suppresses(SuppressibleGpuWork::ScreenPresentation) {
        return Err(
            "render.video_path_ab.initial_gpu_work_suppression содержит \"screen_presentation\": экран не получает кадров и \
             нажатий, сценарий video-budget не сможет ни войти в режим, ни нажать Record. Подавление показа задаётся \
             планом (video_budget_plan.gpu_work_suppression): оно включается уже внутри записи"
                .to_owned(),
        );
    }
    Ok(())
}

/// Состояние идущего прогона.
struct RunState {
    runner: StepRunner,
    slot: MeasurementSlot,
    plan: VideoBudgetPlan,
    heat_start: Option<ThermalSnapshot>,
}

#[derive(Default)]
pub struct VideoBudgetScenario {
    run: Option<RunState>,
    /// Прогон в режиме RAW-сцены; занят вместо `run`, когда тумблер «RAW Scene» включён.
    scene_run: Option<RawSceneRun>,
}

impl VideoBudgetScenario {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ObservingScenario for VideoBudgetScenario {
    fn name(&self) -> &'static str {
        "video-budget"
    }

    fn camera_screen_policy(&self) -> CameraScreenPolicy {
        CameraScreenPolicy::KeepRunning
    }

    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep {
        let plan = context.camera.scenarios().video_budget.clone();
        let launch_observation = context.gpu.render.observe();
        let measure = MeasureObs::from_render(&launch_observation);
        if let Err(reason) = refuse_screen_suppressed_at_launch(measure.as_ref()) {
            return ScenarioStep::Finished(failed(reason));
        }
        // Режим прогона решает действующее значение тумблера «RAW Scene»; план, негодный для сцены (`still`,
        // действия 3A), отвергается здесь, до шагов: `Record` не нажимается.
        let scene_section = context.camera_screen.raw_scene_section().cloned().unwrap_or_default();
        match choose_run_mode(
            context.camera_screen.effective_raw_scene_switch(),
            &plan,
            &scene_section,
        ) {
            Err(error) => return ScenarioStep::Finished(failed(error.to_string())),
            Ok(RunMode::RawScene(scene_plan)) => {
                return match RawSceneRun::start(context, &plan, scene_plan) {
                    Ok(run) => {
                        self.scene_run = Some(run);
                        ScenarioStep::Continue
                    }
                    Err(reason) => ScenarioStep::Finished(failed(reason)),
                };
            }
            Ok(RunMode::Video) => {}
        }
        let slot = MeasurementSlot::default();
        match StepRunner::start(context, build_steps(&plan, &slot), MeasureCapture::EveryTick) {
            Ok(runner) => {
                self.run = Some(RunState {
                    runner,
                    slot,
                    plan,
                    heat_start: None,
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
        if let Some(scene_run) = self.scene_run.as_mut() {
            return match scene_run.tick(context) {
                RunnerTick::Continue => ScenarioStep::Continue,
                RunnerTick::Finished(early_error) => match self.scene_run.take() {
                    Some(finished) => ScenarioStep::Finished(finished.finish(context, early_error)),
                    None => ScenarioStep::Finished(failed("внутреннее состояние прогона сцены отсутствует")),
                },
            };
        }
        let Some(run) = self.run.as_mut() else {
            return ScenarioStep::Continue;
        };
        let heat_start = &mut run.heat_start;
        let tick = run.runner.tick(context, |context| {
            // Экран успокоился, шаги вот-вот начнутся: тепло «до».
            *heat_start = Some(ThermalSnapshot::read(context.services.thermal.as_ref()));
        });
        match tick {
            RunnerTick::Continue => ScenarioStep::Continue,
            RunnerTick::Finished(early_error) => self.finish(context, early_error),
        }
    }
}

impl VideoBudgetScenario {
    fn finish(&mut self, context: &mut ScenarioContext<'_>, early_error: Option<String>) -> ScenarioStep {
        let Some(run) = self.run.take() else {
            return ScenarioStep::Finished(failed("внутреннее состояние сценария video-budget отсутствует"));
        };
        let outcome = run.runner.into_outcome();
        // Файлы прогона по журналу записи (как у сценария `video`): по ним скрипт проверяет и убирает за ним.
        let (all_videos, all_stills) = context.camera_screen.recorded_video_media();
        let recorded_uris = all_videos.into_iter().skip(outcome.baseline_videos).collect();
        let still_uris = all_stills.into_iter().skip(outcome.baseline_stills).collect();
        let measurement = run.slot.take();
        // Раздел `three_a` в строку результата не лезет (предел 32 КиБ): уходит подробностями ДО результата.
        if let Some(measurement) = measurement.as_ref() {
            emit_details(
                context,
                DETAIL_STAGE,
                ThreeAReport::of(&measurement.three_a).detail_items(),
            );
        }
        let report = build_report(ReportInput {
            plan: run.plan,
            measurement,
            clip: outcome.clips.into_iter().next(),
            steps: outcome.records,
            heat_start: run.heat_start,
            heat_end: Some(ThermalSnapshot::read(context.services.thermal.as_ref())),
            recorded_uris,
            still_uris,
            input_refusals: outcome.input_refusals,
            encoder_operating_rate: context.services.facts.encoder_operating_rate(),
            encoder_experiment: context.services.facts.encoder_experiment(),
            early_error,
        });
        let violations = report.violations.clone();
        ScenarioStep::Finished(judged(report, violations))
    }
}

#[cfg(test)]
#[path = "video_budget_tests.rs"]
mod tests;
