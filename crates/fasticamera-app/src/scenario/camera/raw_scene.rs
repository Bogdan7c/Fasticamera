//! Прогон `video-budget` в режиме RAW-сцены: те же нажатия, что у видео, но `Record` снимает сцену (sim-04).
//!
//! Включает режим действующее значение тумблера «RAW Scene» (закреп запуска `--raw-scene` сильнее выбора человека):
//! его спрашивает `VideoBudgetScenario::start`, сюда он передаёт управление. Оркестратор владеет очередью шагов,
//! слотом итога шага, наблюдателем каталога и «снимком до» живых счётчиков; отчёт и вердикт — чистые функции
//! (`raw_scene_report`, `raw_scene_verdict`), чтение сцены — `raw_scene_findings`.
//!
//! Что в режиме сцены НЕ делается и почему названо в отчёте: окно замера видеопути, бюджет GPU, маски подавления,
//! раздел 3A (см. `raw_scene_plan`). План, который сцене не подходит (`still`, действия 3A), отвергается ДО запуска
//! шагов (`raw_scene_plan::choose_run_mode`): `Record` не нажимается, телефон не греется, папки сцены не остаётся.

use camera_android::FullResultSnapshot;
use raw_frame_stream::HubLockCounters;

use super::raw_scene_cost::{FullResultCost, HubLockCost};
use super::raw_scene_findings::{SceneRead, read_scene};
use super::raw_scene_inputs::read_scene_inputs;
use super::raw_scene_inputs_plan::InputsExpectations;
use super::raw_scene_plan::{SceneRunPlan, SkippedItem};
use super::raw_scene_record::{SceneRecord, SceneRunFacts, SceneRunSlot};
use super::raw_scene_report::{ReportInput, SceneLookup, build_report};
use super::raw_scene_watch::{NewScene, NewScenes, SceneDirectoryWatch};
use super::video_budget::{before_recording_steps, setup_steps, teardown_steps};
use super::video_ui_smoke_runner::{MeasureCapture, RunnerTick, StepRunner};
use super::video_ui_smoke_steps::SmokeStep;
use crate::power_measurement::ThermalSnapshot;
use crate::scenario::ScenarioOutcome;
use crate::scenario::observing::{ScenarioContext, judged};
use crate::scene_recording::{RecorderClosing, SceneClosingReport};
use crate::video_budget_config::VideoBudgetPlan;

/// Очередь шагов по плану: подготовка, запись сцены, завершение (то же, что у видео, кроме самой записи).
fn build_steps(
    plan: &VideoBudgetPlan,
    scene_plan: SceneRunPlan,
    watch: SceneDirectoryWatch,
    slot: &SceneRunSlot,
) -> Vec<Box<dyn SmokeStep>> {
    let mut steps = setup_steps(plan);
    steps.extend(before_recording_steps(plan, scene_plan.action_rules));
    steps.push(Box::new(SceneRecord::new(scene_plan, watch, slot.clone())));
    steps.extend(teardown_steps(plan));
    steps
}

/// Снимать ли сцене срез наблюдения рендера и движка на каждом такте.
///
/// Действия управления кадром (3A) подтверждаются состоянием ДВИЖКА (`ControlView` в срезе замера): без среза их
/// исполнение ждало бы подтверждения вечно. Плану без таких действий срез не нужен: сцена идёт, как в `sim-04`, без
/// лишней работы на такте. Окно замера видеопути из этого среза сцена не читает (раздела 3A у сцены нет).
fn scene_measure_capture(plan: &VideoBudgetPlan) -> MeasureCapture {
    let has_camera_control = plan
        .actions
        .iter()
        .chain(&plan.actions_before_recording)
        .any(|action| action.is_camera_control());
    if has_camera_control {
        MeasureCapture::EveryTick
    } else {
        MeasureCapture::Skip
    }
}

/// Живой счётчик копий полного ответа камеры; `None` — движка камеры нет.
fn full_result_now(context: &ScenarioContext<'_>) -> Option<FullResultSnapshot> {
    context
        .camera
        .running()
        .ok()
        .map(|running| running.diagnostics_snapshot().full_result)
}

/// Накопительные замеры замка хаба основного потока кадров прямо сейчас.
fn hub_locks_now(context: &ScenarioContext<'_>) -> HubLockCounters {
    context.camera.raw_stream().hub_lock_counters()
}

/// То же для потока второй камеры: без второй камеры его счётчики стоят на нуле, и в отчёт он попадает, только если
/// вторая камера в сцене была (`scene_had_secondary_stream`).
fn secondary_hub_locks_now(context: &ScenarioContext<'_>) -> HubLockCounters {
    context.camera.secondary_raw_stream().hub_lock_counters()
}

/// Была ли в снятой сцене вторая камера: по итогу закрытия рекордера, а если его нет, — по прочитанной сцене.
fn scene_had_secondary_stream(lookup: &SceneLookup, closing: Option<&SceneClosingReport>) -> bool {
    let recorder_says = closing.and_then(|closing| match &closing.recorder {
        RecorderClosing::Stopped { snapshot, .. } => Some(snapshot.secondary.is_some()),
        RecorderClosing::WriterLost => None,
    });
    recorder_says.unwrap_or_else(|| {
        matches!(
            lookup,
            SceneLookup::Found { read: SceneRead::Closed(findings), .. } if findings.secondary.is_some()
        )
    })
}

/// Что нашлось в каталоге после прогона: сцену называет шаг (папка найдена до конца записи); если шаг провалился
/// раньше, каталог смотрится заново, чтобы идущая или оборванная сцена не потерялась из отчёта.
fn lookup_scene(facts: Option<&SceneRunFacts>, watch: &SceneDirectoryWatch) -> SceneLookup {
    let named = facts.and_then(|facts| facts.new_scene.clone());
    let scene = match named {
        Some(scene) => scene,
        None => match watch.new_scenes() {
            Ok(NewScenes::One(scene)) => scene,
            Ok(NewScenes::None) => return SceneLookup::NotFound,
            Ok(NewScenes::Several(names)) => return SceneLookup::Ambiguous(names),
            Err(error) => return SceneLookup::CatalogUnreadable(error.to_string()),
        },
    };
    found(scene)
}

fn found(scene: NewScene) -> SceneLookup {
    let read = read_scene(&scene.directory);
    SceneLookup::Found { scene, read }
}

/// Идущий прогон в режиме сцены.
pub struct RawSceneRun {
    runner: StepRunner,
    slot: SceneRunSlot,
    watch: SceneDirectoryWatch,
    plan: VideoBudgetPlan,
    skipped: Vec<SkippedItem>,
    heat_start: Option<ThermalSnapshot>,
    full_result_before: Option<FullResultSnapshot>,
    /// Замки хаба «до»: берутся в тот же момент, что и копии ответа (окно одно).
    hub_locks_before: Option<HubLockCounters>,
    /// Замки хаба второй камеры «до»: в отчёт идут, только если вторая камера в сцене была.
    secondary_hub_locks_before: Option<HubLockCounters>,
}

impl RawSceneRun {
    /// Ставит очередь шагов под проверенный план сцены (`choose_run_mode`). `Err` — причина, по которой прогон не
    /// начался (шаги не запускались, `Record` не нажимался).
    pub fn start(
        context: &mut ScenarioContext<'_>,
        plan: &VideoBudgetPlan,
        scene_plan: SceneRunPlan,
    ) -> Result<Self, String> {
        let Some(root) = context.camera_screen.raw_scene_directory() else {
            return Err(
                "RAW Scene включена, но каталог сцен не подключён (сборка без службы сцены или Kotlin не прислал raw_scene.directory)"
                    .to_owned(),
            );
        };
        let watch = SceneDirectoryWatch::begin(root).map_err(|error| error.to_string())?;
        let slot = SceneRunSlot::default();
        let skipped = scene_plan.skipped.clone();
        let steps = build_steps(plan, scene_plan, watch.clone(), &slot);
        let runner = StepRunner::start(context, steps, scene_measure_capture(plan))?;
        Ok(Self {
            runner,
            slot,
            watch,
            plan: plan.clone(),
            skipped,
            heat_start: None,
            full_result_before: None,
            hub_locks_before: None,
            secondary_hub_locks_before: None,
        })
    }

    /// Один тик очереди шагов.
    pub fn tick(&mut self, context: &mut ScenarioContext<'_>) -> RunnerTick {
        let heat_start = &mut self.heat_start;
        let full_result_before = &mut self.full_result_before;
        let hub_locks_before = &mut self.hub_locks_before;
        let secondary_hub_locks_before = &mut self.secondary_hub_locks_before;
        self.runner.tick(context, |context| {
            // Экран успокоился, шаги вот-вот начнутся: тепло и счётчики копий ответа камеры «до».
            *heat_start = Some(ThermalSnapshot::read(context.services.thermal.as_ref()));
            *full_result_before = full_result_now(context);
            *hub_locks_before = Some(hub_locks_now(context));
            *secondary_hub_locks_before = Some(secondary_hub_locks_now(context));
        })
    }

    /// Прогон окончен: читает сцену, считает цену и выносит вердикт.
    pub fn finish(self, context: &mut ScenarioContext<'_>, early_error: Option<String>) -> ScenarioOutcome {
        let outcome = self.runner.into_outcome();
        let facts = self.slot.take();
        let lookup = lookup_scene(facts.as_ref(), &self.watch);
        let full_result = match (self.full_result_before, full_result_now(context)) {
            (Some(before), Some(after)) => Some(FullResultCost::between(&before, &after)),
            _ => None,
        };
        // Поток кадров есть всегда (без камеры источник отдаёт нули), поэтому `None` только если «до» не брали.
        let hub_locks = self
            .hub_locks_before
            .map(|before| HubLockCost::between(&before, &hub_locks_now(context)));
        // Итог закрытия берётся по ИМЕНИ найденной сцены: чужой итог другой сцены не припишется этой.
        let closing = match &lookup {
            SceneLookup::Found { scene, .. } => context.camera_screen.raw_scene_closing(&scene.name),
            SceneLookup::NotFound | SceneLookup::Ambiguous(_) | SceneLookup::CatalogUnreadable(_) => None,
        };
        let hub_locks_secondary = match self.secondary_hub_locks_before {
            Some(before) if scene_had_secondary_stream(&lookup, closing.as_ref()) => {
                Some(HubLockCost::between(&before, &secondary_hub_locks_now(context)))
            }
            Some(_) | None => None,
        };
        // Входы для порта читаются только у закрытой и прочитанной сцены; не открылась читателю входов — замечание.
        let inputs = match &lookup {
            SceneLookup::Found {
                scene,
                read: SceneRead::Closed(_),
            } => Some(read_scene_inputs(&scene.directory, &InputsExpectations::of(&self.plan))),
            SceneLookup::Found { .. }
            | SceneLookup::NotFound
            | SceneLookup::Ambiguous(_)
            | SceneLookup::CatalogUnreadable(_) => None,
        };
        let report = build_report(ReportInput {
            plan: self.plan,
            skipped: self.skipped,
            facts,
            lookup,
            inputs,
            full_result,
            hub_locks,
            hub_locks_secondary,
            closing,
            steps: outcome.records,
            heat_start: self.heat_start,
            heat_end: Some(ThermalSnapshot::read(context.services.thermal.as_ref())),
            input_refusals: outcome.input_refusals,
            early_error,
        });
        let violations = report.violations.clone();
        judged(report, violations)
    }
}

#[cfg(test)]
#[path = "raw_scene_tests.rs"]
mod tests;
