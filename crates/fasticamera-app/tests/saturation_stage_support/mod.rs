//! Общее для тестов стенда насыщения со стадией над мозаикой (`denoise` 05, пакет G1): входы продукта без камеры,
//! часы без пауз, раннер с исполнителем на GPU ПК и учебная стадия «эхо прошлого кадра» (`lab-stages`) под контрактом
//! стенда `BenchMosaicStage`.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "общий модуль тестов: не каждый тест берёт каждую функцию; падение — способ сообщить о провале"
)]

use std::time::Duration;

use ash::vk;
use camera_contract::lens_shading::LensShadingCalibrations;
use fasticamera::camera_screen_config::CameraScreenConfig;
use fasticamera::look_service::LookHandle;
use fasticamera::look_startup::catalog_environment;
use fasticamera::power_measurement::ThermalSnapshot;
use fasticamera::saturation_bench::bench_stage::{BenchStageError, BenchStageFactory, BenchStageId, BenchStageSetup};
use fasticamera::saturation_bench::catalog::CatalogEntry;
use fasticamera::saturation_bench::gpu_executor::GpuWorkloadExecutor;
use fasticamera::saturation_bench::inputs::{InputSources, ProductInputs, gather_inputs};
use fasticamera::saturation_bench::report::{RunSummary, WorkloadRow};
use fasticamera::saturation_bench::runner::{BenchRunner, PauseOutcome, RunClock, RunEvent, ThermalProbe};
use fasticamera::saturation_bench::screen_scene::SurfaceSizePx;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::saturation::{CancelToken, DigestPart, SaturationConfig, digest_counts};
use gpu_vulkan::swapchain::FramesInFlight;
use gpu_vulkan::validation::ValidationMode;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use isp_vulkan::saturation::{BenchMosaicStage, SequenceFrameFacts};
use lab_stages::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};
use lab_stages::stages::{passthrough, teaching_echo};
use look_presets::PresetStoreConfig;
use render_loop::config::RenderLoopConfig;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

/// Имя учебной стадии в фабрике тестов.
pub const ECHO_STAGE: BenchStageId = BenchStageId("teaching_echo");
/// Имя пустой стадии `lab-stages` (ни одной команды) в фабрике тестов.
pub const PASSTHROUGH_STAGE: BenchStageId = BenchStageId("passthrough");
/// Доля прошлого кадра у учебной стадии в тестах: наибольшая (0,9) — память кадров окна видна и через 16 кадров
/// (0,9¹⁶ ≈ 0,19), поэтому «отпечаток без сброса» отличался бы.
pub const ECHO_HISTORY_WEIGHT: f64 = 0.9;
/// Метка части отпечатка учебной стадии: сколько кадров в её памяти.
pub const ECHO_MEMORY_PART: &str = "echo_memory_frames";

pub fn gpu_context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. Установите {SKIP_ENV}=1, чтобы пропустить GPU-тесты осознанно"),
    }
}

/// Входы продукта без камеры: запасной сенсор, без карты теней, библиотека пресетов в памяти.
pub fn product_inputs() -> ProductInputs {
    let render = RenderLoopConfig::default();
    let look = LookHandle::in_memory(&PresetStoreConfig::default(), &catalog_environment(&render)).expect("библиотека");
    let screen = CameraScreenConfig::default();
    let lens_shading = LensShadingCalibrations::none();
    gather_inputs(&InputSources {
        engine_status: None,
        lens_shading: &lens_shading,
        render_config: &render,
        look: Some(&look),
        screen: &screen,
    })
}

struct NoPause;

impl RunClock for NoPause {
    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
    fn pause(&self, _duration: Duration, _cancel: &CancelToken) -> PauseOutcome {
        PauseOutcome::Elapsed
    }
}

struct NoThermal;

impl ThermalProbe for NoThermal {
    fn snapshot(&self) -> ThermalSnapshot {
        ThermalSnapshot {
            status: None,
            headroom: None,
            error: Some("на ПК теплового сервиса нет".to_owned()),
        }
    }
}

/// Окно стенда: 2 слота, прогрев 100 мс, окно `measure_ms`.
pub fn bench_window(measure_ms: u64) -> SaturationConfig {
    SaturationConfig {
        frames_in_flight: FramesInFlight::new(2).unwrap(),
        warmup: Duration::from_millis(100),
        measure: Duration::from_millis(measure_ms),
        timeline_step: Duration::from_millis(100),
        fence_timeout: Duration::from_secs(60),
    }
}

/// Прогон работ раннером на исполнителе GPU ПК с фабрикой стадий тестов.
pub fn run_entries(context: &GpuContext, entries: &[&'static CatalogEntry], measure_ms: u64) -> RunSummary {
    run_entries_with(context, entries, measure_ms, Box::new(EchoFactory))
}

/// То же с фабрикой стадий `factory` и входами продукта (кандидаты шумодава — `TemporalStageFactory`).
pub fn run_entries_with(
    context: &GpuContext,
    entries: &[&'static CatalogEntry],
    measure_ms: u64,
    factory: Box<dyn BenchStageFactory>,
) -> RunSummary {
    run_entries_with_inputs(context, product_inputs(), entries, measure_ms, factory)
}

/// Прогон работ раннером с явно переданными [`ProductInputs`] (например, с реальной картой теней устройства).
pub fn run_entries_with_inputs(
    context: &GpuContext,
    inputs: ProductInputs,
    entries: &[&'static CatalogEntry],
    measure_ms: u64,
    factory: Box<dyn BenchStageFactory>,
) -> RunSummary {
    let mut executor = GpuWorkloadExecutor::new(
        context.clone(),
        inputs,
        bench_window(measure_ms),
        SurfaceSizePx::ONEPLUS_11,
    )
    .with_stage_factory(factory);
    let mut observer = |_event: RunEvent| {};
    let summary = BenchRunner {
        executor: &mut executor,
        clock: &NoPause,
        thermal: &NoThermal,
        observer: &mut observer,
        cooldown_between: Duration::ZERO,
    }
    .run(entries, &CancelToken::new());
    drop(executor);
    summary
}

pub fn row<'a>(summary: &'a RunSummary, name: &str) -> &'a WorkloadRow {
    summary.rows.iter().find(|row| row.name == name).expect("строка работы")
}

/// Учебная стадия `lab-stages` под контрактом стенда: память — плоскость f32 размера кадра (`TeachingEcho::new`).
pub struct EchoBenchStage {
    inner: Box<dyn LabStage>,
    memory_bytes: u64,
    label: &'static str,
}

impl EchoBenchStage {
    /// Стадия под плоскость `extent` со слотами `frame_slots` и долей прошлого кадра [`ECHO_HISTORY_WEIGHT`].
    pub fn new(context: &GpuContext, extent: vk::Extent2D, frame_slots: usize) -> Self {
        let setup = StageGpuSetup {
            context,
            extent,
            frame_slots,
        };
        let mut inner = (teaching_echo::FACTORY.create)(&setup).expect("учебная стадия создана");
        inner.apply_knobs(&history_weight_knobs());
        Self {
            inner,
            memory_bytes: u64::from(extent.width) * u64::from(extent.height) * 4,
            label: ECHO_STAGE.0,
        }
    }

    /// Пустая стадия `lab-stages` под тем же контрактом: памяти GPU нет, команд нет.
    pub fn passthrough(context: &GpuContext, extent: vk::Extent2D, frame_slots: usize) -> Self {
        let setup = StageGpuSetup {
            context,
            extent,
            frame_slots,
        };
        Self {
            inner: (passthrough::FACTORY.create)(&setup).expect("пустая стадия создана"),
            memory_bytes: 0,
            label: PASSTHROUGH_STAGE.0,
        }
    }
}

/// Ручки учебной стадии с долей прошлого кадра [`ECHO_HISTORY_WEIGHT`] (через набор настроек — так ручку проверяют).
fn history_weight_knobs() -> StageKnobs {
    let registry = lab_stages::StageRegistry::builtin();
    let mut settings = lab_stages::SettingsSet::defaults(&registry);
    settings
        .set_knob(
            teaching_echo::STAGE.id,
            teaching_echo::HISTORY_WEIGHT.id,
            ECHO_HISTORY_WEIGHT,
        )
        .expect("ручка в диапазоне");
    settings
        .stage(teaching_echo::STAGE.id)
        .expect("учебная стадия в наборе")
        .knobs()
        .clone()
}

impl MosaicStage for EchoBenchStage {
    fn access(&self) -> MosaicStageAccess {
        self.inner.access()
    }
    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.inner.check(frame)
    }
    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.inner.record(command_buffer, frame)
    }
    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.inner.release_slot_after_fence(frame_slot)
    }
}

impl BenchMosaicStage for EchoBenchStage {
    fn label(&self) -> &'static str {
        self.label
    }
    fn prepare_frame(&mut self, _facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        // Учебной стадии факты не нужны (сдвиг и шум она не учитывает).
        Ok(())
    }
    fn reset_for_digest(&mut self) {
        self.inner.reset_memory(MemoryReset::Requested);
    }
    fn memory_bytes(&self) -> u64 {
        self.memory_bytes
    }
    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        let frames = match self.inner.memory_state() {
            StageMemoryState::Holding { frames } => frames,
            StageMemoryState::Empty | StageMemoryState::Stateless => 0,
        };
        Ok(vec![DigestPart {
            label: ECHO_MEMORY_PART,
            digest: digest_counts(&[u32::try_from(frames).unwrap_or(u32::MAX)]),
        }])
    }
}

/// Фабрика тестов: знает учебную стадию «эхо» и пустую стадию.
pub struct EchoFactory;

impl BenchStageFactory for EchoFactory {
    fn create(
        &self,
        id: BenchStageId,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Box<dyn BenchMosaicStage>, BenchStageError> {
        match id {
            ECHO_STAGE => Ok(Box::new(EchoBenchStage::new(
                setup.context,
                setup.extent,
                setup.frame_slots,
            ))),
            PASSTHROUGH_STAGE => Ok(Box::new(EchoBenchStage::passthrough(
                setup.context,
                setup.extent,
                setup.frame_slots,
            ))),
            _ => Err(BenchStageError::Unknown { id: id.0 }),
        }
    }
}
