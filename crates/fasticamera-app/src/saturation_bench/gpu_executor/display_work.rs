//! Построение и исполнение работ `scopes_*` и `display_*` стенда насыщения (вынесено из `gpu_executor.rs`).

use gpu_vulkan::saturation::{
    CancelToken, PassTimeSummary, SaturationBench, SaturationConfig, SaturationWorkload, WorkloadDigest,
};
use isp_vulkan::saturation::{
    AccumulateDiagnostic, DEFAULT_GRAY_CODE, SceneContent, ScopesSaturation, ScopesSaturationConfig,
};
use scope_contract::{CieDiagram, HistogramMode, ScopeKind, ScopeRequest, VectorscopeAxes};
use ui_draw::draw_list::LiveImage;
use ui_render_vulkan::LiveImageInput;
use ui_render_vulkan::saturation::{
    BackdropCadence, FrameComposition, SaturationScene, UiFrameSaturation, UiFrameSaturationConfig,
};

use super::super::backdrop::{BackdropFailures, IspBackdrop};
use super::super::catalog::{DisplayScreen, ScopeAblation, ScopeInputKind, ScopeShape};
use super::super::draw_filter::DrawFilter;
use super::super::extras::{PictureSizePx, WorkloadExtras};
use super::super::inputs::PipelineKind;
use super::super::report::{FailureKind, SceneSummary, UiCountersSummary, WorkloadFailure};
use super::super::screen_scene::summarize;
use super::{
    BenchWork, BuildError, GpuWorkloadExecutor, NATURAL_SCENE_SEED, SCOPE_PICTURE_BENCH_MEASURE, failure_text,
};
use crate::saturation_bench::catalog::BackdropRhythm;

/// Приборы и размер картинки, на котором они считали (в отчёт идёт настоящий размер, а не умолчание).
pub(super) struct ScopesWork {
    work: ScopesSaturation,
    picture: PictureSizePx,
}

impl BenchWork for ScopesWork {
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
    fn extras(&self) -> WorkloadExtras {
        WorkloadExtras {
            scope_picture: Some(self.picture),
            ..WorkloadExtras::default()
        }
    }
}

/// Кадр показа: адаптер UI + всё, что должно жить, пока GPU читает его сцену.
pub(super) struct DisplayWork {
    /// Первым в списке полей: уничтожается раньше картинки приборов (порядок полей = порядок уничтожения).
    ui: UiFrameSaturation,
    /// Приборы, чья картинка лежит в таблице живых картинок сцены (только CALIBRATE).
    _scopes: Option<ScopesSaturation>,
    backdrop_failures: BackdropFailures,
    scene: SceneSummary,
}

impl BenchWork for DisplayWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut self.ui
    }
    fn slots(&self) -> usize {
        self.ui.config().frames_in_flight.get()
    }
    fn pass_times(&self) -> PassTimeSummary {
        self.ui.pass_times()
    }
    fn take_failure(&mut self) -> Option<String> {
        if self.backdrop_failures.count() > 0 {
            return Some(format!(
                "фон кадра не опубликован {} раз",
                self.backdrop_failures.count()
            ));
        }
        (self.ui.release_failures() > 0)
            .then(|| format!("освобождение слотов UI: {} ошибок", self.ui.release_failures()))
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        self.ui.output_digest().map_err(|error| error.to_string())
    }
    fn scene(&self) -> Option<SceneSummary> {
        Some(self.scene)
    }
    fn ui_counters(&self) -> Option<UiCountersSummary> {
        let counters = self.ui.renderer_counters();
        Some(UiCountersSummary {
            frames_recorded: counters.frames_recorded,
            glass_groups: counters.glass_groups,
            shape_instances: counters.shape_instances,
            glyph_instances: counters.glyph_instances,
            images_drawn: counters.images_drawn,
            live_images_drawn: counters.live_images_drawn,
            live_images_missing: counters.live_images_missing,
            pyramid_rebuilds: counters.pyramid_rebuilds,
            pyramid_reuses: counters.pyramid_reuses,
        })
    }
}

impl GpuWorkloadExecutor {
    pub(super) fn build_scopes(
        &mut self,
        shape: ScopeShape,
        input: ScopeInputKind,
        diagnostic: Option<AccumulateDiagnostic>,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        // Размер картинки и положение глаза — из настоящей раскладки экрана калибровки.
        let layout_request = self.calibrate_scope_request()?;
        let (kind, axes, histogram_mode, cie_diagram) = match shape {
            ScopeShape::Waveform => (
                ScopeKind::Waveform,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::default(),
                CieDiagram::default(),
            ),
            ScopeShape::LumaWaveform => (
                ScopeKind::LumaWaveform,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::default(),
                CieDiagram::default(),
            ),
            ScopeShape::Parade => (
                ScopeKind::RgbParade,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::default(),
                CieDiagram::default(),
            ),
            ScopeShape::VectorscopeYcbcr => (
                ScopeKind::Vectorscope,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::default(),
                CieDiagram::default(),
            ),
            ScopeShape::VectorscopeOklab => (
                ScopeKind::Vectorscope,
                VectorscopeAxes::OklabAb,
                HistogramMode::default(),
                CieDiagram::default(),
            ),
            ScopeShape::HistogramRgb => (
                ScopeKind::Histogram,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::Rgb,
                CieDiagram::default(),
            ),
            ScopeShape::HistogramParade => (
                ScopeKind::Histogram,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::Parade,
                CieDiagram::default(),
            ),
            ScopeShape::HistogramLuma => (
                ScopeKind::Histogram,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::Luma,
                CieDiagram::default(),
            ),
            ScopeShape::CieXy => (
                ScopeKind::Cie,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::default(),
                CieDiagram::Xy1931,
            ),
            ScopeShape::CieUv => (
                ScopeKind::Cie,
                VectorscopeAxes::YCbCrBt709,
                HistogramMode::default(),
                CieDiagram::UvPrime1976,
            ),
        };
        // Размер картинки — по форме вида (вектороскоп — квадрат, вписанный в зону), как просит настоящий экран.
        let request = ScopeRequest {
            kind,
            vectorscope_axes: axes,
            histogram_mode,
            cie_diagram,
            image_size: kind.picture_shape().fit_in(layout_request.image_size),
            ..layout_request
        };
        let picture = PictureSizePx {
            width: request.image_size.width(),
            height: request.image_size.height(),
        };
        let work = self.scopes_for(&request, scope_content(input), diagnostic)?;
        Ok(Box::new(ScopesWork { work, picture }))
    }

    /// Запрос прибора раздела CALIBRATE: размер картинки и положение глаза из раскладки экрана.
    fn calibrate_scope_request(&mut self) -> Result<ScopeRequest, BuildError> {
        let plan = self.plan()?;
        plan.scene(DisplayScreen::Calibrate).scope_request.ok_or_else(|| {
            BuildError(WorkloadFailure::new(
                FailureKind::BuildFailed,
                "экран CALIBRATE не попросил прибор: размер картинки взять неоткуда",
            ))
        })
    }

    fn scopes_for(
        &self,
        request: &ScopeRequest,
        content: SceneContent,
        diagnostic: Option<AccumulateDiagnostic>,
    ) -> Result<ScopesSaturation, BuildError> {
        let config = ScopesSaturationConfig {
            viewfinder: self.viewfinder_config(),
            input_content: content,
            kind: request.kind,
            vectorscope_axes: request.vectorscope_axes,
            histogram_mode: request.histogram_mode,
            cie_diagram: request.cie_diagram,
            scan: request.scan,
            picture_size: request.image_size,
            frame_slots: self.slots(),
            diagnostic,
            ..ScopesSaturationConfig::default()
        };
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        Ok(ScopesSaturation::new_synthetic(&self.context, config, params)?)
    }

    pub(super) fn build_display(
        &mut self,
        composition: FrameComposition,
        screen: DisplayScreen,
        rhythm: BackdropRhythm,
        filter: DrawFilter,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let slots = self.slots();
        let (draw_list, viewfinder, scope_request) = {
            let scene = self.plan()?.scene(screen);
            (filter.apply(&scene.draw_list), scene.viewfinder, scene.scope_request)
        };
        // Состав сцены в результате — фактический, после фильтра (а не весь экран).
        let summary = summarize(&draw_list, self.surface);
        // Приборы: настоящая картинка панели считается один раз, дальше только читается кадрами показа.
        let (scopes, live_images) = match (screen, scope_request) {
            (DisplayScreen::Calibrate, Some(request)) => {
                let mut scopes = self.scopes_for(
                    &request,
                    SceneContent::Natural {
                        seed: NATURAL_SCENE_SEED,
                    },
                    None, // diagnostic: продуктовый шейдер накопления
                )?;
                self.compute_scope_picture_once(&mut scopes)?;
                let view = scopes.scopes().output_view().ok_or_else(|| {
                    BuildError(WorkloadFailure::new(
                        FailureKind::BuildFailed,
                        "приборы не записали картинку для панели экрана",
                    ))
                })?;
                (Some(scopes), vec![(LiveImage::ColorScope, LiveImageInput { view })])
            }
            _ => (None, Vec::new()),
        };
        let failures = BackdropFailures::default();
        let backdrop = IspBackdrop::new(&self.context, &self.inputs, slots, failures.clone())?;
        let config = UiFrameSaturationConfig {
            target_extent: ash::vk::Extent2D {
                width: self.surface.width,
                height: self.surface.height,
            },
            frames_in_flight: self.bench.frames_in_flight,
            composition,
            backdrop_cadence: match rhythm {
                BackdropRhythm::NewFrameEveryFrame => BackdropCadence::NewFrameEveryFrame,
                BackdropRhythm::SameFrame => BackdropCadence::SameFrame,
            },
            ..UiFrameSaturationConfig::default()
        };
        let scene = SaturationScene {
            draw_list,
            live_images,
            viewfinder,
            backdrop: Box::new(backdrop),
        };
        let ui = UiFrameSaturation::new(&self.context, config, scene)?;
        Ok(Box::new(DisplayWork {
            ui,
            _scopes: scopes,
            backdrop_failures: failures,
            scene: summary,
        }))
    }

    /// Один короткий прогон приборов: после него картинка прибора записана и лежит в `SHADER_READ_ONLY_OPTIMAL`.
    fn compute_scope_picture_once(&self, scopes: &mut ScopesSaturation) -> Result<(), BuildError> {
        let config = SaturationConfig {
            warmup: std::time::Duration::ZERO,
            measure: SCOPE_PICTURE_BENCH_MEASURE,
            timeline_step: SCOPE_PICTURE_BENCH_MEASURE,
            ..self.bench
        };
        let fail = |what: String| BuildError(WorkloadFailure::new(FailureKind::BuildFailed, what));
        let mut bench = SaturationBench::new(&self.context, config)
            .map_err(|error| fail(format!("стенд картинки прибора: {error}")))?;
        let report = bench
            .run(scopes, &CancelToken::new())
            .map_err(|error| fail(format!("прогон картинки прибора: {error}")))?;
        if report.total_completed_frames() == 0 {
            return Err(fail("приборы не завершили ни одного кадра картинки панели".to_owned()));
        }
        if let Some(error) = scopes.take_failure() {
            return Err(fail(format!("приборы картинки панели: {error}")));
        }
        scopes.reset_statistics();
        Ok(())
    }
}

/// Вариант накопления GPU по записи каталога.
pub(super) fn scope_diagnostic(ablation: ScopeAblation) -> AccumulateDiagnostic {
    match ablation {
        ScopeAblation::Empty => AccumulateDiagnostic::Empty,
        ScopeAblation::ReadOnly => AccumulateDiagnostic::ReadOnly,
        ScopeAblation::SkipWrite => AccumulateDiagnostic::SkipWrite,
        ScopeAblation::WriteCellZero => AccumulateDiagnostic::WriteCellZero,
        ScopeAblation::WriteSpread => AccumulateDiagnostic::WriteSpread,
        ScopeAblation::Aggregated => AccumulateDiagnostic::Aggregated,
        ScopeAblation::Runs4 => AccumulateDiagnostic::Runs4,
        ScopeAblation::Runs8 => AccumulateDiagnostic::Runs8,
        ScopeAblation::Runs16 => AccumulateDiagnostic::Runs16,
    }
}

pub(super) fn scope_content(input: ScopeInputKind) -> SceneContent {
    match input {
        ScopeInputKind::Natural => SceneContent::Natural {
            seed: NATURAL_SCENE_SEED,
        },
        ScopeInputKind::UniformGray => SceneContent::UniformGray {
            code: DEFAULT_GRAY_CODE,
        },
    }
}
