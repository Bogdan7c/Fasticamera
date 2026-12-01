//! Общий стенд GPU-тестов шва: цепочка V4 на маленьком синтетическом кадре, readback выхода и мозаики.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "тестовая опора: падение и есть способ сообщить о провале; не все тесты берут все помощники"
)]

use ash::vk;
use camera_contract::capabilities::{LensShading, RawSupport};
use camera_contract::fixtures::main_wide_camera;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::frame_sink::{FrameSink, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::saturation::HostRawFrame;
use gpu_vulkan::validation::ValidationMode;
use isp_model::cfa::BayerPattern;
use isp_model::color::dng::{CameraNeutral, DngColorProfile};
use isp_model::image::DisplayGamut;
use isp_model::levels::NormalizationLevels;
use isp_model::params::IspParams;
use isp_model::sensor::SensorDescription;
use isp_vulkan::plane_meaning::{PLANE_MEANING_UNIFORM_BYTES, PlaneMeaning, PlaneMeaningBindings, PlaneMeaningFacts};
use isp_vulkan::quality::{
    MosaicStageSlot, QualityOutputFormat, StreamGeneration, VideoFrameInput, VideoHeadroomConfig, VideoHeadroomWorkload,
};
use isp_vulkan::saturation::{ProductParamsRecipe, Raw10Frame, SceneContent, synthesize_raw10};

pub mod capture;
pub mod ledger;

/// Размер кадра тестов (кратен 4 для RAW10).
pub const WIDTH: u32 = 64;
/// Высота кадра тестов.
pub const HEIGHT: u32 = 48;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

/// Контекст GPU с полной validation; нет GPU — паника, если не попросили пропуск явно.
pub fn gpu_context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. {SKIP_ENV}=1 — пропустить осознанно"),
    }
}

/// Validation не нашла ни одной ошибки.
pub fn assert_no_validation_errors(context: &GpuContext) {
    context.wait_idle().unwrap();
    let report = context.validation_report();
    assert_eq!(report.errors, 0, "validation: {report:?}");
}

/// Синтетический кадр RAW10 с зерном `seed`.
pub fn frame(seed: u32) -> Raw10Frame {
    synthesize_raw10(PixelSize::new(WIDTH, HEIGHT), SceneContent::Natural { seed }, 0).unwrap()
}

/// Сцена-пробник (рампа, круги, шахматка): резкие края, на которых фильтр по соседям заметно меняет мозаику.
pub fn probe_frame() -> Raw10Frame {
    synthesize_raw10(PixelSize::new(WIDTH, HEIGHT), SceneContent::Probe, 0).unwrap()
}

/// Параметры качественного пути продукта для синтетического кадра основной камеры.
pub fn params() -> IspParams {
    let RawSupport::Supported(info) = main_wide_camera().capabilities.raw else {
        panic!("у образца основной камеры есть RAW");
    };
    let sensor = SensorDescription::new(
        BayerPattern::BGGR,
        NormalizationLevels::new([64.0; 4], 1023.0).unwrap(),
        DngColorProfile::from_calibration_sets(&info.color_calibration).unwrap(),
        LensShading::NotApplied,
    );
    ProductParamsRecipe::quality(DisplayGamut::Srgb)
        .resolve(&sensor, CameraNeutral::new([0.5, 1.0, 0.6]).unwrap())
        .unwrap()
}

/// Итог одного кадра: выход цепочки и плоскость мозаики после кадра.
pub struct FrameRun {
    /// Выход (rgba16f, построчно).
    pub output: Vec<[f32; 4]>,
    /// Плоскость мозаики ПОСЛЕ кадра: Menon пишет в неё итоговый зелёный. На зелёных местах CFA зелёный равен
    /// входу Menon, то есть выходу стадии; на красных и синих — нет ([`green_sites`]).
    pub green_plane: Vec<f32>,
}

/// Значения на зелёных местах CFA (BGGR: `x + y` нечётно) — там плоскость после кадра равна входу Menon.
pub fn green_sites(plane: &[f32]) -> Vec<f32> {
    plane
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let (x, y) = (*index as u32 % WIDTH, *index as u32 / WIDTH);
            (x + y) % 2 == 1
        })
        .map(|(_, value)| *value)
        .collect()
}

/// Цепочка V4 продукта на кадре тестов: шумодав-прототип выключен, выход fp16 (сравнение без округления).
pub struct V4Bench {
    pub context: GpuContext,
    pub workload: VideoHeadroomWorkload,
    pub sink: OffscreenFrameSink,
    pub params: IspParams,
}

impl V4Bench {
    pub fn new(context: &GpuContext) -> Self {
        let mut config = VideoHeadroomConfig {
            frame_slots: 1,
            output_format: QualityOutputFormat::HalfFloat,
            ..VideoHeadroomConfig::default()
        };
        config.temporal_denoise.enabled = false;
        let workload = VideoHeadroomWorkload::new(context, extent(), &config).unwrap();
        let sink = OffscreenFrameSink::new(
            context,
            &OffscreenFrameSinkDesc {
                extent: extent(),
                format_policy: config.output_format.storage_policy(),
                frame_slots: 1,
                reader: ConsumerStage::Compute,
            },
        )
        .unwrap();
        Self {
            context: context.clone(),
            workload,
            sink,
            params: params(),
        }
    }

    /// Кадр через продуктовый `record` (без шва вовсе).
    pub fn run_product(&mut self, raw: &Raw10Frame, sequence: u64) -> FrameRun {
        self.run(raw, StreamGeneration(1), sequence, None)
    }

    /// Кадр через `record_with_mosaic_stage` с поданным слотом.
    pub fn run_with(
        &mut self,
        raw: &Raw10Frame,
        stream: StreamGeneration,
        sequence: u64,
        slot: MosaicStageSlot<'_>,
    ) -> FrameRun {
        self.run(raw, stream, sequence, Some(slot))
    }

    /// Как [`Self::run_with`], но ошибку записи кадра возвращает (кадр не отправлен, слот не собирается).
    pub fn try_run_with(
        &mut self,
        raw: &Raw10Frame,
        stream: StreamGeneration,
        sequence: u64,
        slot: MosaicStageSlot<'_>,
    ) -> Result<FrameRun, String> {
        self.try_run(raw, stream, sequence, Some(slot))
    }

    fn run(
        &mut self,
        raw: &Raw10Frame,
        stream: StreamGeneration,
        sequence: u64,
        slot: Option<MosaicStageSlot<'_>>,
    ) -> FrameRun {
        self.try_run(raw, stream, sequence, slot).unwrap()
    }

    fn try_run(
        &mut self,
        raw: &Raw10Frame,
        stream: StreamGeneration,
        sequence: u64,
        slot: Option<MosaicStageSlot<'_>>,
    ) -> Result<FrameRun, String> {
        let host = HostRawFrame::new(&self.context, raw.width, raw.height, raw.row_stride_bytes, &raw.bytes).unwrap();
        let source = host.source();
        let input = VideoFrameInput {
            source: &source,
            params: &self.params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            stream,
            sequence,
            presentation_time_ns: 0,
        };
        let context = self.context.clone();
        let workload = &mut self.workload;
        let sink = &mut self.sink;
        run_one_shot_blocking(&context, |command_buffer| {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            let outcome = match slot {
                None => workload.record(command_buffer, 0, &input, sink),
                Some(slot) => workload.record_with_mosaic_stage(command_buffer, 0, &input, slot, sink),
            };
            outcome.map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                what: error.to_string(),
            })?;
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok(())
        })
        .map_err(|error| error.to_string())?;
        self.sink.after_submit(0).unwrap();
        self.workload.collect(0).unwrap();
        let output = read_storage_image_rgba(self.sink.image(0).unwrap(), self.sink.last_use(0).unwrap()).unwrap();
        let green_plane = self
            .workload
            .planes()
            .mosaic()
            .read_back_blocking()
            .unwrap()
            .chunks_exact(4)
            .map(|bytes| f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .collect();
        Ok(FrameRun { output, green_plane })
    }
}

/// Размер плоскостей тестов.
pub fn extent() -> vk::Extent2D {
    vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    }
}

/// Смысл плоскости для кадра, собранного тестом вручную (без писателя): uniform записан из фактов параметров
/// [`params`], карта — заглушка «пропуск» (виньетирования в этих параметрах нет). Буферы живут в структуре.
pub struct DetachedMeaning {
    _parameters: HostBuffer,
    _lens_shading_map: HostBuffer,
    pub meaning: PlaneMeaning,
}

impl DetachedMeaning {
    pub fn new(context: &GpuContext) -> Self {
        let facts = PlaneMeaningFacts::for_levels_pass(&params(), extent());
        let mut parameters =
            HostBuffer::new(context, PLANE_MEANING_UNIFORM_BYTES, HostBufferUsage::UniformParameters).unwrap();
        parameters.write_bytes(0, &facts.uniform_bytes()).unwrap();
        // Заголовок карты (3 × uvec4) с нулевым флагом «включено» — как заглушка писателя.
        let mut lens_shading_map = HostBuffer::new(context, 48, HostBufferUsage::ReadOnlyStorage).unwrap();
        lens_shading_map.write_bytes(0, &[0_u8; 48]).unwrap();
        let bindings = PlaneMeaningBindings::new(parameters.binding(), lens_shading_map.binding()).unwrap();
        Self {
            meaning: PlaneMeaning::new(facts, bindings),
            _parameters: parameters,
            _lens_shading_map: lens_shading_map,
        }
    }
}
