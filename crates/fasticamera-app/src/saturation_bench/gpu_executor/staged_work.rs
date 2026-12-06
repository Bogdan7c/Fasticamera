//! Работы со стадией над мозаикой и видоискатель через плоскость (план `denoise`, сессия 05, пакет G1).
//!
//! Дочерний модуль исполнителя: ему нужны `BenchWork` и поля исполнителя, а `gpu_executor.rs` у предела размера.
//! * `PlaneViewfinder` — передний проход → [стадия] → видоискатель из плоскости (кадр 4096×3072);
//! * `HeadroomV4WithStage` — стенд V4 со стадией в шве (кадр 4096×2304);
//! * `PlaneCutUnshaded` — оба члена налога разреза с виньетированием, выключенным в параметрах (пакет I).
//!
//! Строка со стадией идёт на серии кадров (`SequenceConfig::default()`: 8 кадров, сдвиг по кругу, шум сенсора) и с
//! детерминированным отпечатком (`DigestRecipe::DEFAULT_TAIL`: после окна сброс стадии и 16 блокирующих кадров —
//! они идут в `finish()`, до чтения отпечатка и картинки пары). Без стадии — один кадр по кругу, как у слитого прохода.
//!
//! Паритет стадии-кандидата на устройстве (пакет G2, [`GpuWorkloadExecutor::stage_parity_for`]) — после освобождения
//! работы строки, на кадре со стороной в [`STAGE_PARITY_SIDE_DIVISOR`] раз меньше (эталон CPU полного кадра слишком
//! долог на телефоне).

use camera_contract::geometry::PixelSize;
use isp_model::params::IspParams;
use isp_vulkan::saturation::{
    BenchFrames, DigestRecipe, HostedStage, PlaneViewfinderSaturation, PlaneViewfinderSaturationConfig,
    ProductSplitViewfinderSaturation, SceneContent, SequenceConfig, SequenceScene,
};

use super::*;
use crate::saturation_bench::bench_stage::{BenchStageFactory, BenchStageId, BenchStageSetup, StageChoice};
use crate::saturation_bench::catalog::FusedViewfinderBenchMode;
use crate::saturation_bench::fused_stage;
use crate::saturation_bench::headroom_variant;
use crate::saturation_bench::stage_parity::{StageParityOutcome, StageParityRequest};

/// Видоискатель через плоскость и число пайплайнов, созданных до прогона (после конструктора с прогревом).
struct PlaneViewfinderWork {
    work: PlaneViewfinderSaturation,
    pipelines_created_before_run: u64,
}

impl BenchWork for PlaneViewfinderWork {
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
    /// Кадры отпечатка после окна (только у строки со стадией; без неё — ничего).
    fn finish(&mut self) -> Result<(), String> {
        self.work
            .replay_for_digest_blocking()
            .map_err(|error| error.to_string())
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.work.output_digest().map_err(|error| error.to_string())
    }
    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        self.work.output_pixels().map(Some).map_err(|error| error.to_string())
    }
    fn digest_note(&self) -> Option<String> {
        let frames = self.work.counters().digest_frames;
        (frames > 0).then(|| format!("digest_after_reset_frames={frames}"))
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

/// Продуктовый разделённый видоискатель со статистикой AWB (`plane_cut_awb`, 08).
struct ProductSplitViewfinderWork {
    work: ProductSplitViewfinderSaturation,
    pipelines_created_before_run: u64,
}

impl BenchWork for ProductSplitViewfinderWork {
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

/// Стенд V4 со стадией в шве.
struct HeadroomStageWork(HeadroomSaturation);

impl BenchWork for HeadroomStageWork {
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
        self.0.replay_for_digest_blocking().map_err(|error| error.to_string())
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.0.output_digest().map_err(|error| error.to_string())
    }
    fn digest_note(&self) -> Option<String> {
        let frames = self.0.digest_frames();
        (frames > 0).then(|| format!("digest_after_reset_frames={frames}"))
    }
    fn extras(&self) -> WorkloadExtras {
        WorkloadExtras {
            gpu_memory: Some(self.0.gpu_memory()),
            ..WorkloadExtras::default()
        }
    }
}

/// Сцена серии по выбору сцены каталога: пробник — пробник, иначе «натура» серии.
fn sequence_scene(scene: SceneOverride) -> SequenceScene {
    match scene {
        SceneOverride::Content(SceneContent::Probe) => SequenceScene::Probe,
        SceneOverride::Content(SceneContent::Natural { seed }) => SequenceScene::Natural { seed },
        SceneOverride::KeepKindDefault | SceneOverride::Content(SceneContent::UniformGray { .. }) => {
            SequenceScene::Natural {
                seed: NATURAL_SCENE_SEED,
            }
        }
    }
}

/// Серия кадров строки со стадией на сцене `scene`.
pub(super) fn stage_sequence(scene: SceneOverride) -> SequenceConfig {
    SequenceConfig {
        scene: sequence_scene(scene),
        ..SequenceConfig::default()
    }
}

impl From<crate::saturation_bench::bench_stage::BenchStageError> for BuildError {
    fn from(error: crate::saturation_bench::bench_stage::BenchStageError) -> Self {
        Self(WorkloadFailure::new(FailureKind::BuildFailed, error.to_string()))
    }
}

impl GpuWorkloadExecutor {
    /// Тот же исполнитель с фабрикой стадий-кандидатов (пакет G2 регистрирует кандидатов шумодава; тесты — свою).
    #[must_use]
    pub fn with_stage_factory(mut self, factory: Box<dyn BenchStageFactory>) -> Self {
        self.stages = factory;
        self
    }

    /// Стадия `id` под плоскость `width × height` со слотами стенда (создаётся целиком до окна замера).
    pub(super) fn create_stage(&self, id: BenchStageId, width: u32, height: u32) -> Result<HostedStage, BuildError> {
        let setup = BenchStageSetup {
            context: &self.context,
            extent: ash::vk::Extent2D { width, height },
            frame_slots: self.slots(),
        };
        Ok(HostedStage::Stage(self.stages.create(id, &setup)?))
    }

    pub(super) fn build_plane_viewfinder(
        &self,
        stage: StageChoice,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        self.build_plane_viewfinder_with_params(stage, scene, params)
    }

    /// Член налога разреза без виньетирования: тот же путь, что у строк `plane_cut_*`, но параметры кадра — продукта с
    /// выключенной картой теней (`ProductInputs::params_without_lens_shading`) у ОБОИХ путей.
    pub(super) fn build_plane_cut_unshaded(
        &self,
        path: PlaneCutPath,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params_without_lens_shading(PipelineKind::Viewfinder)?;
        match path {
            PlaneCutPath::Fused => self.build_viewfinder_with_params(ViewfinderVariant::AwbNever, scene, params),
            PlaneCutPath::Plane => self.build_plane_viewfinder_with_params(StageChoice::NoStage, scene, params),
        }
    }

    /// Слитый проход варианта `variant` с готовыми параметрами кадра (продукт или опыт над ними).
    pub(super) fn build_viewfinder_with_params(
        &self,
        variant: ViewfinderVariant,
        scene: SceneOverride,
        params: IspParams,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let mut config = viewfinder_variant::configure(variant, self.viewfinder_config());
        scene.apply_to(&mut config.content);
        let work = ViewfinderSaturation::new_synthetic(&self.context, config, params)?;
        Ok(Box::new(ViewfinderWork::new(work)))
    }

    /// Видоискатель через плоскость с готовыми параметрами кадра.
    fn build_plane_viewfinder_with_params(
        &self,
        stage: StageChoice,
        scene: SceneOverride,
        params: IspParams,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        // Те же настройки, что у слитого прохода строки `AwbNever` (пара сравнивает путь, а не конфиг).
        let mut fused = viewfinder_variant::configure(ViewfinderVariant::AwbNever, self.viewfinder_config());
        scene.apply_to(&mut fused.content);
        let mut config = PlaneViewfinderSaturationConfig::matching(&fused);
        let hosted = match stage {
            StageChoice::NoStage => HostedStage::NoStage,
            StageChoice::NoStageOnSequence => {
                config.frames = BenchFrames::Sequence(stage_sequence(scene));
                config.digest = DigestRecipe::DEFAULT_TAIL;
                HostedStage::NoStage
            }
            StageChoice::Candidate { id } | StageChoice::CostOnly { id } => {
                config.frames = BenchFrames::Sequence(stage_sequence(scene));
                config.digest = DigestRecipe::DEFAULT_TAIL;
                self.create_stage(id, config.frame_size.width, config.frame_size.height)?
            }
        };
        let work = PlaneViewfinderSaturation::new_synthetic(&self.context, config, params, hosted)?;
        let pipelines_created_before_run = work.isp().variant_stats().created_in_frame;
        Ok(Box::new(PlaneViewfinderWork {
            work,
            pipelines_created_before_run,
        }))
    }

    /// Продуктовый разделённый видоискатель со статистикой AWB (`plane_cut_awb`).
    pub(super) fn build_product_split_viewfinder(
        &self,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        let mut config = viewfinder_variant::configure(ViewfinderVariant::Product, self.viewfinder_config());
        scene.apply_to(&mut config.content);
        let work = ProductSplitViewfinderSaturation::new_synthetic(&self.context, config, params)?;
        let pipelines_created_before_run = work.isp().variant_stats().created_in_frame;
        Ok(Box::new(ProductSplitViewfinderWork {
            work,
            pipelines_created_before_run,
        }))
    }

    pub(super) fn build_headroom_with_stage(
        &self,
        stage: StageChoice,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let mut config = HeadroomSaturationConfig::default();
        config.headroom.frame_slots = self.slots();
        headroom_variant::apply(HeadroomExperiment::PRODUCT, &mut config.headroom);
        let hosted = match stage {
            // Без стадии — тот же V4, что строка `HeadroomV4`: один кадр по кругу, отпечаток последнего кадра.
            StageChoice::NoStage => HostedStage::NoStage,
            StageChoice::NoStageOnSequence => {
                config.frames = BenchFrames::Sequence(stage_sequence(scene));
                config.digest = DigestRecipe::DEFAULT_TAIL;
                HostedStage::NoStage
            }
            StageChoice::Candidate { id } | StageChoice::CostOnly { id } => {
                config.frames = BenchFrames::Sequence(stage_sequence(scene));
                config.digest = DigestRecipe::DEFAULT_TAIL;
                self.create_stage(id, config.frame_size.width, config.frame_size.height)?
            }
        };
        let params = self.inputs.params(PipelineKind::Quality)?;
        let work = HeadroomSaturation::new_synthetic_with_stage(&self.context, config, params, hosted)?;
        Ok(Box::new(HeadroomStageWork(work)))
    }

    /// Паритет стадии-кандидата строки на этом устройстве (`stage_parity`): после освобождения работы строки, вне окна
    /// замера и вне сторожа пайплайнов (паритет создаёт свой слой и свой передний проход). `None` — у строки нет
    /// стадии-кандидата или фабрика паритета не умеет.
    pub(super) fn stage_parity_for(&self, entry: &CatalogEntry) -> Option<StageParityOutcome> {
        if let WorkloadKind::MotionAlign { resolution, variant } = entry.kind {
            return self.motion_stage_parity(resolution, variant);
        }
        if let WorkloadKind::ScreenPreviewViewfinder { mode } = entry.kind {
            return Some(self.screen_preview_stage_parity(mode, entry.scene));
        }
        let (id, pipeline, host_size) = match entry.kind {
            WorkloadKind::PlaneViewfinder {
                stage: StageChoice::Candidate { id },
            } => (id, PipelineKind::Viewfinder, self.viewfinder_config().frame_size),
            WorkloadKind::FusedRawViewfinder {
                mode: FusedViewfinderBenchMode::Fused { sampler, spatial },
            } => (
                fused_stage::stage_id_for(spatial.into_model(), sampler.into_model()),
                PipelineKind::Viewfinder,
                self.viewfinder_config().frame_size,
            ),
            WorkloadKind::HeadroomV4WithStage {
                stage: StageChoice::Candidate { id },
            } => (
                id,
                PipelineKind::Quality,
                HeadroomSaturationConfig::default().frame_size,
            ),
            WorkloadKind::HeadroomV4Tuned(experiment) => {
                let id = experiment.spatial_stage?;
                if fused_stage::resolve(id).is_err() {
                    return None;
                }
                (
                    id,
                    PipelineKind::Quality,
                    headroom_variant::frame_size_for(experiment.frame_size),
                )
            }
            _ => return None,
        };
        // Сцена — как у строки (сборка строки уже проверила, что вид её умеет).
        let scene = match scene_override(entry.kind, entry.scene) {
            Ok(scene) => scene,
            Err(error) => {
                return Some(StageParityOutcome::Unavailable {
                    reason: error.to_string(),
                });
            }
        };
        let params = match self.inputs.params(pipeline) {
            Ok(params) => params,
            Err(error) => {
                return Some(StageParityOutcome::Unavailable {
                    reason: format!("параметры строки: {error}"),
                });
            }
        };
        let request = StageParityRequest {
            context: &self.context,
            params: &params,
            frame_size: stage_parity_frame_size(host_size),
            sequence: stage_sequence(scene),
            frames: isp_vulkan::saturation::DEFAULT_DIGEST_FRAMES,
        };
        self.stages.device_parity(id, &request)
    }
}

/// Во сколько раз сторона кадра паритета меньше стороны кадра строки (4096×3072 → 1024×768, 4096×2304 → 1024×576):
/// эталон CPU на полном кадре — ≈ 1,5 с на кадр на ПК и ×2–3 на телефоне (`temporal_stage::device_parity`).
const STAGE_PARITY_SIDE_DIVISOR: u32 = 4;

/// Кадр паритета для кадра строки `host` (стороны остаются кратны 4: RAW10 пакуется по 4 отсчёта, ячейка CFA — 2×2).
fn stage_parity_frame_size(host: PixelSize) -> PixelSize {
    let side = |value: u32| (value / STAGE_PARITY_SIDE_DIVISOR / 4 * 4).max(4);
    PixelSize::new(side(host.width), side(host.height))
}
