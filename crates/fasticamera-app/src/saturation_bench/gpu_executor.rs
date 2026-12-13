//! Исполнитель работ стенда насыщения на настоящем GPU.
//!
//! На каждую работу каталога: снять базу живых объектов Vulkan → создать работу → проверить число слотов →
//! прогнать [`SaturationBench`] → забрать результаты (времена проходов, первая ошибка работы, счётчики UI) →
//! дождаться GPU и ПОЛНОСТЬЮ освободить работу → сверить живые объекты с базой. Следующая работа создаётся только
//! после возврата этой (V4 ≈ 360 МиБ, снимок ≈ 400 МиБ: две сразу на телефоне не нужны и не честны).
//! Ошибка любого шага — типизированный провал строки ([`WorkloadFailure`]), остальные работы идут дальше.
//!
//! Исполнитель принимает `&GpuContext` и не создаёт его: на телефоне это долгоживущий контекст диагностик,
//! в тестах — контекст теста.

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::saturation::{
    CancelToken, OutputPixels, PassTimeSummary, SaturationBench, SaturationConfig, SaturationError, SaturationReport,
    SaturationWorkload, WorkloadDigest,
};
use isp_vulkan::saturation::{
    HeadroomSaturation, HeadroomSaturationConfig, SaturationWorkError, StillSaturation, StillSaturationConfig,
    ViewfinderSaturation, ViewfinderSaturationConfig,
};
use ui_render_vulkan::saturation::FrameComposition;

use super::catalog::{
    BackdropRhythm, BenchSummaryPlan, CatalogEntry, DisplayScreen, PlaneCutPath, ScopeInputKind, ViewfinderVariant,
    WorkloadKind,
};
use super::digest_report::DigestOutcome;
use super::draw_filter::DrawFilter;
use super::extras::WorkloadExtras;
use super::headroom_tuning::HeadroomExperiment;
use super::headroom_variant;
use super::inputs::{PipelineKind, ProductInputs};
use super::look_parity_run::measure_look_parity;
use super::pair_comparison::PairComparison;
use super::report::{FailureKind, Measurement, SceneSummary, UiCountersSummary, WorkloadFailure};
use super::runner::{ExecutedWorkload, WorkloadExecutor};
use super::screen_scene::{ScreenPlan, ScreenPlanError, SurfaceSizePx};
use super::still_variant::StillTuning;
use super::viewfinder_variant;

mod demosaic_work;
mod denoise_profile_work;
mod display_work;
mod fused_work;
mod look_work;
mod motion_work;
mod pair_pixels;
mod pipeline_watch;
mod scene_choice;
mod screen_preview_work;
mod staged_work;
mod video_chain_work;

use display_work::scope_diagnostic;
use pipeline_watch::PipelineWatch;
use scene_choice::{SceneOverride, scene_override};

/// Зерно «натурной» сцены (один и тот же кадр от прогона к прогону).
const NATURAL_SCENE_SEED: u32 = 0x5EED_16A0;
/// Окно короткого прогона, которым приборы один раз считают картинку для панели экрана калибровки.
const SCOPE_PICTURE_BENCH_MEASURE: std::time::Duration = std::time::Duration::from_millis(50);

/// Работа, собранная для стенда, со всем, что нужно забрать после прогона.
trait BenchWork {
    /// Работа как цель стенда.
    fn workload(&mut self) -> &mut dyn SaturationWorkload;
    /// Сколько слотов у работы (обязано равняться `frames_in_flight` стенда).
    fn slots(&self) -> usize;
    fn pass_times(&self) -> PassTimeSummary;
    /// Первая ошибка, случившаяся внутри работы за прогон.
    fn take_failure(&mut self) -> Option<String>;
    /// Дозавершение после прогона (проявки снимка и т. п.).
    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn scene(&self) -> Option<SceneSummary> {
        None
    }
    fn ui_counters(&self) -> Option<UiCountersSummary> {
        None
    }
    /// Дайджест выхода последнего кадра. Звать ПОСЛЕ прогона, `finish()` и `wait_idle`, до освобождения работы.
    /// Отказ чтения — текст причины (строка замера из-за него не срывается).
    fn output_digest(&mut self) -> Result<WorkloadDigest, String>;
    /// Факт о прочитанном кадре для результата (см. `DigestOutcome::Computed::frame_note`).
    fn digest_note(&self) -> Option<String> {
        None
    }
    /// Байты картинки выхода для сравнения «эталон и вариант». `Ok(None)` — работа картинку не отдаёт.
    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        Ok(None)
    }
    /// Дополнительные факты строки, которые знает сама работа (размер картинки прибора, созданные пайплайны).
    fn extras(&self) -> WorkloadExtras {
        WorkloadExtras::default()
    }
}

fn failure_text(error: Option<SaturationWorkError>) -> Option<String> {
    error.map(|error| error.to_string())
}

/// Слитый проход видоискателя и число пайплайнов, созданных до начала прогона (после конструктора).
struct ViewfinderWork {
    work: ViewfinderSaturation,
    pipelines_created_before_run: u64,
}

impl ViewfinderWork {
    fn new(work: ViewfinderSaturation) -> Self {
        let pipelines_created_before_run = work.isp().variant_stats().created_in_frame;
        Self {
            work,
            pipelines_created_before_run,
        }
    }
}

impl BenchWork for ViewfinderWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut self.work
    }
    fn slots(&self) -> usize {
        self.work.slots()
    }
    fn pass_times(&self) -> PassTimeSummary {
        self.work.pass_times()
    }
    fn take_failure(&mut self) -> Option<String> {
        failure_text(self.work.take_failure())
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.work.output_digest().map_err(|error| error.to_string())
    }
    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        self.work.output_pixels().map(Some).map_err(|error| error.to_string())
    }
    fn digest_note(&self) -> Option<String> {
        self.work.counters().last_frame_had_statistics.map(|had| {
            if had {
                "last_frame=awb_statistics".to_owned()
            } else {
                "last_frame=no_awb_statistics".to_owned()
            }
        })
    }
    fn extras(&self) -> WorkloadExtras {
        let created_now = self.work.isp().variant_stats().created_in_frame;
        WorkloadExtras {
            pipelines_created_during_run: Some(created_now.saturating_sub(self.pipelines_created_before_run)),
            gpu_memory: Some(self.work.gpu_memory()),
            ..WorkloadExtras::default()
        }
    }
}

struct HeadroomWork(HeadroomSaturation);

impl BenchWork for HeadroomWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut self.0
    }
    fn slots(&self) -> usize {
        self.0.slots()
    }
    fn pass_times(&self) -> PassTimeSummary {
        self.0.pass_times()
    }
    fn take_failure(&mut self) -> Option<String> {
        failure_text(self.0.take_failure())
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.0.output_digest().map_err(|error| error.to_string())
    }
}

struct StillWork(StillSaturation);

impl BenchWork for StillWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut self.0
    }
    fn slots(&self) -> usize {
        self.0.slots()
    }
    fn pass_times(&self) -> PassTimeSummary {
        self.0.pass_times()
    }
    fn take_failure(&mut self) -> Option<String> {
        failure_text(self.0.take_failure())
    }
    fn finish(&mut self) -> Result<(), String> {
        self.0.finish_pending_blocking().map_err(|error| error.to_string())
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.0.output_digest().map_err(|error| error.to_string())
    }
}

struct BuildError(WorkloadFailure);

impl From<SaturationWorkError> for BuildError {
    fn from(error: SaturationWorkError) -> Self {
        Self(WorkloadFailure::new(FailureKind::BuildFailed, error.to_string()))
    }
}

impl From<ScreenPlanError> for BuildError {
    fn from(error: ScreenPlanError) -> Self {
        Self(WorkloadFailure::new(FailureKind::BuildFailed, error.to_string()))
    }
}

impl From<ui_render_vulkan::saturation::UiSaturationError> for BuildError {
    fn from(error: ui_render_vulkan::saturation::UiSaturationError) -> Self {
        Self(WorkloadFailure::new(FailureKind::BuildFailed, error.to_string()))
    }
}

/// Исполнитель на настоящем GPU.
pub struct GpuWorkloadExecutor {
    context: GpuContext,
    inputs: ProductInputs,
    bench: SaturationConfig,
    surface: SurfaceSizePx,
    /// Списки рисования экранов: строятся один раз при первой работе показа (или приборов).
    plan: Option<Result<ScreenPlan, ScreenPlanError>>,
    /// Картинки эталонов прогона и отчёты вариантов («эталон и вариант», см. `compare_pairs`).
    comparison: PairComparison,
    /// Стадии-кандидаты строк по имени (`bench_stage`; умолчание — без стадий, см. `with_stage_factory`).
    stages: Box<dyn super::bench_stage::BenchStageFactory>,
}

impl GpuWorkloadExecutor {
    pub fn new(context: GpuContext, inputs: ProductInputs, bench: SaturationConfig, surface: SurfaceSizePx) -> Self {
        Self {
            context,
            inputs,
            bench,
            surface,
            plan: None,
            comparison: PairComparison::default(),
            stages: Box::new(super::bench_stage::NoCandidateStages),
        }
    }

    fn slots(&self) -> usize {
        self.bench.frames_in_flight.get()
    }

    /// Списки рисования экранов (строятся один раз).
    fn plan(&mut self) -> Result<&ScreenPlan, ScreenPlanError> {
        if self.plan.is_none() {
            self.plan = Some(ScreenPlan::build(&self.inputs, self.surface));
        }
        match self.plan.as_ref() {
            Some(Ok(plan)) => Ok(plan),
            Some(Err(error)) => Err(error.clone()),
            None => unreachable!("план записан строкой выше"),
        }
    }

    fn build(&mut self, entry: &CatalogEntry) -> Result<Box<dyn BenchWork>, BuildError> {
        // Сцена каталога: вид работы, который её не умеет, — отказ сборки, а не тихая подмена «натурой».
        let scene = scene_override(entry.kind, entry.scene)?;
        match entry.kind {
            WorkloadKind::Viewfinder { variant } => self.build_viewfinder(variant, scene),
            WorkloadKind::Scopes { shape, input } => self.build_scopes(shape, input, None),
            WorkloadKind::ScopesAblated { shape, ablation } => {
                self.build_scopes(shape, ScopeInputKind::Natural, Some(scope_diagnostic(ablation)))
            }
            WorkloadKind::Compositor => self.build_display(
                FrameComposition::CompositorOnly,
                DisplayScreen::Photo,
                BackdropRhythm::NewFrameEveryFrame,
                DrawFilter::All,
            ),
            WorkloadKind::Display { screen, rhythm, filter } => {
                self.build_display(FrameComposition::CompositorThenUi, screen, rhythm, filter)
            }
            WorkloadKind::HeadroomV4 => self.build_headroom(HeadroomExperiment::PRODUCT, scene),
            WorkloadKind::HeadroomV4Tuned(experiment) => self.build_tuned_headroom(experiment, scene),
            WorkloadKind::Still => self.build_still(StillTuning::PRODUCT, scene),
            WorkloadKind::StillTuned { tuning } => self.build_still(tuning, scene),
            WorkloadKind::ViewfinderLook { look } => self.build_viewfinder_look(&look.recipe(&self.inputs), scene),
            WorkloadKind::LookParity { look } => self.build_look_parity(look),
            WorkloadKind::PlaneViewfinder { stage } => self.build_plane_viewfinder(stage, scene),
            WorkloadKind::ProductSplitViewfinder => self.build_product_split_viewfinder(scene),
            WorkloadKind::PlaneCutUnshaded { path } => self.build_plane_cut_unshaded(path, scene),
            WorkloadKind::HeadroomV4WithStage { stage } => self.build_headroom_with_stage(stage, scene),
            WorkloadKind::MotionAlign { resolution, variant } => self.build_motion_align(resolution, variant),
            WorkloadKind::FusedRawViewfinder { mode } => self.build_fused_raw_viewfinder(mode, scene),
            WorkloadKind::ScreenPreviewViewfinder { mode } => self.build_screen_preview_viewfinder(mode, scene),
            WorkloadKind::DenoiseProfile { variant } => self.build_denoise_profile(variant, scene),
            WorkloadKind::VideoChain16b {
                grid,
                stab_margin_cells,
                denoise,
                tone_base,
                color_mode,
            } => self.build_video_chain_16b(grid, stab_margin_cells, denoise, tone_base, color_mode, scene),
            WorkloadKind::VideoChainSummary {
                grid,
                denoise,
                tail_summary,
                front_summary,
                denoise_summary,
            } => self.build_video_chain_summary(
                grid,
                denoise,
                BenchSummaryPlan {
                    tail: tail_summary,
                    front: front_summary,
                    denoise: denoise_summary,
                },
                scene,
            ),
            WorkloadKind::VideoStab07 {
                grid,
                denoise,
                tone_base,
                color_mode,
                warp,
            } => self.build_video_stab_07(grid, denoise, tone_base, color_mode, warp, scene),
        }
    }

    fn viewfinder_config(&self) -> ViewfinderSaturationConfig {
        let mut config = ViewfinderSaturationConfig::default();
        config.isp.frame_slots = self.slots();
        config
    }

    fn build_viewfinder(
        &self,
        variant: ViewfinderVariant,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        self.build_viewfinder_with_params(variant, scene, params)
    }

    fn build_headroom(
        &self,
        experiment: HeadroomExperiment,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let mut config = HeadroomSaturationConfig::default();
        config.headroom.frame_slots = self.slots();
        scene.apply_to(&mut config.content);
        headroom_variant::apply(experiment, &mut config.headroom);
        let params = self.inputs.params(PipelineKind::Quality)?;
        let work = HeadroomSaturation::new_synthetic(&self.context, config, params)?;
        Ok(Box::new(HeadroomWork(work)))
    }

    fn build_still(&self, tuning: StillTuning, scene: SceneOverride) -> Result<Box<dyn BenchWork>, BuildError> {
        let mut config = tuning.configure(StillSaturationConfig {
            frame_slots: self.slots(),
            ..StillSaturationConfig::default()
        });
        scene.apply_to(&mut config.content);
        let params = match tuning.tone_model {
            Some(model) => self.inputs.params_with_tone_model(PipelineKind::Quality, model)?,
            None => self.inputs.params(PipelineKind::Quality)?,
        };
        let work = StillSaturation::new_synthetic(&self.context, config, params)?;
        Ok(Box::new(StillWork(work)))
    }

    /// Прогон стенда по собранной работе; освобождение — снаружи.
    fn run_bench(&self, work: &mut dyn BenchWork, cancel: &CancelToken) -> Result<SaturationReport, WorkloadFailure> {
        let mut bench = SaturationBench::new(&self.context, self.bench)
            .map_err(|error| WorkloadFailure::new(FailureKind::BenchFailed, error.to_string()))?;
        let result = bench.run(work.workload(), cancel);
        drop(bench);
        result.map_err(|error| bench_failure(&error, work.take_failure()))
    }
}

/// Ошибка стенда с типизированной причиной самой работы, если она её запомнила.
fn bench_failure(error: &SaturationError, work_failure: Option<String>) -> WorkloadFailure {
    match work_failure {
        Some(cause) => WorkloadFailure::new(FailureKind::WorkloadReportedFailure, format!("{cause}; стенд: {error}")),
        None => WorkloadFailure::new(FailureKind::BenchFailed, error.to_string()),
    }
}

impl WorkloadExecutor for GpuWorkloadExecutor {
    fn execute(&mut self, entry: &CatalogEntry, cancel: &CancelToken) -> Result<ExecutedWorkload, WorkloadFailure> {
        let baseline = self.context.live_objects();
        let outcome = self.execute_and_release(entry, cancel);
        // Работа уже уничтожена (область видимости `execute_and_release` закрыта): живые объекты вернулись к базе.
        if let Err(error) = self.context.wait_idle() {
            return Err(WorkloadFailure::new(
                FailureKind::ReleaseFailed,
                format!("ожидание GPU: {error}"),
            ));
        }
        let differences = self.context.live_objects().differences_from(&baseline);
        let executed = outcome?;
        if !differences.is_empty() {
            let text: Vec<String> = differences
                .iter()
                .map(|(kind, before, after)| format!("{kind:?} {before}->{after}"))
                .collect();
            return Err(WorkloadFailure::new(
                FailureKind::ObjectsNotReleased,
                format!(
                    "после освобождения работы живых объектов Vulkan стало иначе: {}",
                    text.join(", ")
                ),
            ));
        }
        Ok(executed)
    }
}

impl GpuWorkloadExecutor {
    /// Создаёт, гонит и уничтожает работу. Всё, что держит GPU-объекты работы, живёт ТОЛЬКО внутри этого метода.
    fn execute_and_release(
        &mut self,
        entry: &CatalogEntry,
        cancel: &CancelToken,
    ) -> Result<ExecutedWorkload, WorkloadFailure> {
        let mut work = self.build(entry).map_err(|error| error.0)?;
        let pipeline_watch = PipelineWatch::after_build(&self.context);
        let expected_slots = self.slots();
        if work.slots() != expected_slots {
            let actual = work.slots();
            self.release(work);
            return Err(WorkloadFailure::new(
                FailureKind::SlotsMismatch,
                format!("у работы {actual} слотов, у стенда {expected_slots}"),
            ));
        }
        let run = self.run_bench(work.as_mut(), cancel);
        let finish = work.finish();
        let pipelines_created =
            pipeline_watch.created_during_run(&self.context, work.extras().pipelines_created_during_run);
        let reported = work.take_failure();
        let executed = run.and_then(|report| {
            if let Err(error) = &finish {
                return Err(WorkloadFailure::new(FailureKind::ReleaseFailed, error.clone()));
            }
            if let Some(cause) = reported {
                return Err(WorkloadFailure::new(FailureKind::WorkloadReportedFailure, cause));
            }
            let measurement = Measurement::of(&report, &work.pass_times());
            // Дайджест строго ПОСЛЕ окна замера, `finish()` и `wait_idle`: чтение блокирующее и цену не искажает.
            let digest = self.digest_of(work.as_mut());
            let pixels = self.pixels_for_comparison(entry, work.as_mut());
            let mut extras = WorkloadExtras {
                pipelines_created_during_run: Some(pipelines_created),
                ..work.extras()
            };
            // Память пишут только группы, которые её обещают: строки прежних групп не меняются.
            extras.gpu_memory = extras.gpu_memory.filter(|_| entry.group.reports_gpu_memory());
            Ok((
                ExecutedWorkload {
                    measurement,
                    scene: work.scene(),
                    ui: work.ui_counters(),
                    digest,
                    extras,
                },
                pixels,
            ))
        });
        self.release(work);
        // Сравнение «эталон и вариант» — после освобождения работы: картинка уже прочитана в байты.
        executed.map(|(mut done, pixels)| {
            done.extras.pair_picture = pixels.fact();
            let pair = self.comparison.note_for(entry.name, pixels);
            done.extras.pair_gate = pair.gate;
            if let Some(note) = pair.text {
                done.digest = done.digest.with_extra_note(&note);
            }
            // Паритет на синтетических сценах — после освобождения работы: его линейка заводит свои ISP.
            if let WorkloadKind::LookParity { look } = entry.kind {
                done.extras.parity = Some(measure_look_parity(&self.context, &self.inputs, look));
            }
            // Паритет стадии-кандидата на устройстве — тоже после освобождения: свой слой и свой передний проход.
            done.extras.stage_parity = self.stage_parity_for(entry);
            done
        })
    }

    /// Дайджест выхода работы после прогона. Отказ не срывает строку: он становится `Unavailable`.
    fn digest_of(&self, work: &mut dyn BenchWork) -> DigestOutcome {
        let result = match self.context.wait_idle() {
            Ok(()) => work.output_digest(),
            Err(error) => Err(format!("ожидание GPU перед дайджестом: {error}")),
        };
        DigestOutcome::from_result(result, work.digest_note())
    }

    /// Освобождение работы: GPU дочитал всё, потом уничтожение.
    fn release(&self, work: Box<dyn BenchWork>) {
        if let Err(error) = self.context.wait_idle() {
            tracing::error!(target: "fasticamera::saturation", %error, "GPU не дождались перед освобождением работы");
        }
        drop(work);
    }
}
