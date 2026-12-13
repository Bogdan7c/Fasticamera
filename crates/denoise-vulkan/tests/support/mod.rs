//! Общий стенд GPU-тестов временного слоя: синтетические кадры с шумом по модели, запуск кадра слоя через шов V4
//! на настоящем GPU, чтение памяти назад и эталон CPU (`denoise-model`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "тестовая опора: падение и есть способ сообщить о провале; не все тесты берут все помощники"
)]

use std::sync::Arc;
use std::time::Duration;

pub mod lens_map;
pub mod preview_raw;
pub mod scenes;
pub mod summary_rig;

use ash::vk;
use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::capabilities::{LensShading, RawSupport};
use camera_contract::fixtures::main_wide_camera;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use camera_motion::{PixelDistance, StreamEpoch, StreamKey, TargetToReference};
use denoise_model::{
    AccumulationLimit, AlignmentTolerance, BayerLayout, ClipPlane, CountPlane, FrameAlignment, FrameExposure,
    FrameInput, FrameResult, GainPlane, HistorySampler, MemoryLedger, MosaicPlane, NoiseCheckParams, NoiseThresholds,
    PlaneGeometry, PlaneOrigin, PlaneTransform, SaturationLevel, SaturationMap, SensorSaturation, TemporalMemory,
    TemporalParams, TemporalVariant,
};
use denoise_vulkan::ablation::TemporalAblation;
use denoise_vulkan::layout::{decode_counts, decode_values};
use denoise_vulkan::{
    AlignmentReference, HistoryPrecision, MemoryForm, TemporalDenoiser, TemporalDenoiserConfig, TemporalFrameFacts,
};
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::validation::ValidationMode;
use isp_model::cfa::BayerPattern;
use isp_model::color::dng::{CameraNeutral, DngColorProfile};
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::{LensShadingGainMap, LensShadingStep};
use isp_model::levels::NormalizationLevels;
use isp_model::params::IspParams;
use isp_model::sensor::SensorDescription;
use isp_vulkan::plane_meaning::{PLANE_MEANING_UNIFORM_BYTES, PlaneMeaning, PlaneMeaningBindings, PlaneMeaningFacts};
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, StreamGeneration,
};
use isp_vulkan::saturation::ProductParamsRecipe;
use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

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

/// Все четыре раскладки (паттерн смысла плоскости и раскладка эталона).
pub const LAYOUTS: [(BayerPattern, BayerLayout); 4] = [
    (BayerPattern::RGGB, BayerLayout::Rggb),
    (BayerPattern::GRBG, BayerLayout::Grbg),
    (BayerPattern::GBRG, BayerLayout::Gbrg),
    (BayerPattern::BGGR, BayerLayout::Bggr),
];

/// Модель шума тестов: σ ≈ 0,0063 у чёрного, ≈ 0,018 при 0,3 (в единицах плоскости при g = 1).
pub fn noise_model() -> NoiseModel {
    NoiseModel::from_channels([
        ChannelNoise {
            shot: 1.0e-3,
            read: 4.0e-5,
        },
        ChannelNoise {
            shot: 1.1e-3,
            read: 4.5e-5,
        },
        ChannelNoise {
            shot: 0.9e-3,
            read: 3.5e-5,
        },
        ChannelNoise {
            shot: 1.2e-3,
            read: 5.0e-5,
        },
    ])
    .unwrap()
}

/// Модель шума, растянутая на `iso_scale` (ISO выше в столько раз: дробовой член ∝ ISO, чтение ∝ ISO²).
pub fn noise_model_at_iso(iso_scale: f64) -> NoiseModel {
    let base = noise_model();
    let channels = noise_model::QuadPosition::all().map(|position| {
        let channel = base.channel(position);
        ChannelNoise {
            shot: channel.shot * iso_scale,
            read: channel.read * iso_scale * iso_scale,
        }
    });
    NoiseModel::from_channels(channels).unwrap()
}

pub fn thresholds(model: NoiseModel) -> NoiseThresholds {
    NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    })
}

/// Параметры уровней основной камеры (баланс по нейтрали [0,5; 1; 0,6]: R ×2, G ×1, B ×1,67) с раскладкой `pattern`.
pub fn isp_params(pattern: BayerPattern) -> IspParams {
    let RawSupport::Supported(info) = main_wide_camera().capabilities.raw else {
        panic!("у образца основной камеры есть RAW");
    };
    let sensor = SensorDescription::new(
        pattern,
        NormalizationLevels::new([64.0; 4], 1023.0).unwrap(),
        DngColorProfile::from_calibration_sets(&info.color_calibration).unwrap(),
        LensShading::NotApplied,
    );
    let mut params = ProductParamsRecipe::quality(DisplayGamut::Srgb)
        .resolve(&sensor, CameraNeutral::new([0.5, 1.0, 0.6]).unwrap())
        .unwrap();
    params.pattern = pattern;
    params
}

/// Виньетирование смысла плоскости в тесте.
#[derive(Clone)]
pub enum Shading {
    /// Не применялось: карта — заглушка «пропуск», усиление — один баланс, обрезка одна на кадр.
    NotApplied,
    /// Настоящая неоднородная карта: усиление и «свой белый точки» (обрезка) меняются по кадру.
    Map(Arc<LensShadingGainMap>),
}

/// Смысл плоскости без писателя: uniform из фактов и буфер карты виньетирования. Буферы живут в структуре.
pub struct DetachedMeaning {
    _parameters: HostBuffer,
    _lens_shading_map: HostBuffer,
    pub meaning: PlaneMeaning,
}

impl DetachedMeaning {
    pub fn new(context: &GpuContext, pattern: BayerPattern, extent: vk::Extent2D) -> Self {
        Self::with_shading(context, pattern, extent, &Shading::NotApplied)
    }

    pub fn with_shading(context: &GpuContext, pattern: BayerPattern, extent: vk::Extent2D, shading: &Shading) -> Self {
        let mut params = isp_params(pattern);
        if let Shading::Map(map) = shading {
            params.lens_shading = LensShadingStep::Apply(Arc::clone(map));
        }
        let facts = PlaneMeaningFacts::for_levels_pass(&params, extent);
        let mut parameters =
            HostBuffer::new(context, PLANE_MEANING_UNIFORM_BYTES, HostBufferUsage::UniformParameters).unwrap();
        parameters.write_bytes(0, &facts.uniform_bytes()).unwrap();
        let map_bytes = lens_map::pack(shading, extent);
        let mut lens_shading_map =
            HostBuffer::new(context, map_bytes.len() as u64, HostBufferUsage::ReadOnlyStorage).unwrap();
        lens_shading_map.write_bytes(0, &map_bytes).unwrap();
        let bindings = PlaneMeaningBindings::new(parameters.binding(), lens_shading_map.binding()).unwrap();
        Self {
            meaning: PlaneMeaning::new(facts, bindings),
            _parameters: parameters,
            _lens_shading_map: lens_shading_map,
        }
    }
}

/// Детерминированный генератор (splitmix64) с нормальным распределением (Бокс — Мюллер).
pub struct Noise(u64);

impl Noise {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1))
    }

    fn next_unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        // 53 старших бита → (0, 1].
        ((z >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    }

    pub fn gaussian(&mut self) -> f64 {
        let radius = (-2.0 * self.next_unit().ln()).sqrt();
        radius * (std::f64::consts::TAU * self.next_unit()).cos()
    }
}

/// Сцена теста: размер, раскладка, параметры слоя. Держит GPU-ресурсы кадра и эталон CPU.
pub struct Bench {
    pub context: GpuContext,
    pub extent: vk::Extent2D,
    pub pattern: BayerPattern,
    pub geometry: PlaneGeometry,
    pub meaning: DetachedMeaning,
    /// Вход стадии: «на месте» — она же выход; «чтение соседей» — выход уровней (только чтение).
    pub plane: DeviceBuffer,
    /// Черновик и выход режима «чтение соседей» (у цепочки V4 это её плоскости `QualityPlanes`, не слоя).
    pub scratch: DeviceBuffer,
    pub output: DeviceBuffer,
    pub denoiser: TemporalDenoiser,
    pub variant: TemporalVariant,
    pub params: TemporalParams,
    pub precision: HistoryPrecision,
    /// Учёт эталона CPU (ведётся теми же фактами, что и учёт слоя).
    pub reference_ledger: MemoryLedger,
    pub sequence: u64,
}

/// Общие параметры по умолчанию в тестах.
pub fn temporal_params(limit: f32, sampler: HistorySampler) -> TemporalParams {
    TemporalParams {
        limit: AccumulationLimit::new(limit).unwrap(),
        sampler,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    }
}

pub fn stream() -> StreamKey {
    StreamKey {
        camera: CameraId::new("0").unwrap(),
        epoch: StreamEpoch(1),
    }
}

/// Экспозиция «10 мс × ISO».
pub fn exposure(iso: u32) -> FrameExposure {
    FrameExposure::Known(ExposureProduct::from_result(Duration::from_millis(10), iso).unwrap())
}

/// Чистый сдвиг: точка текущего кадра `p` была в памяти в `p + (dx, dy)`.
pub fn shift(dx: f64, dy: f64) -> FrameAlignment {
    homography([[1.0, 0.0, dx], [0.0, 1.0, dy], [0.0, 0.0, 1.0]])
}

pub fn homography(matrix: [[f64; 3]; 3]) -> FrameAlignment {
    FrameAlignment::Aligned {
        transform: PlaneTransform::from_buffer(&TargetToReference { matrix }, PlaneOrigin { left: 0, top: 0 }),
        expected_error: PixelDistance(0.1),
    }
}

/// Как звать шов в тестовом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageCall {
    /// Как цепочка V4: `check`, потом `record`.
    CheckThenRecord,
    /// Только `record` (владелец пропустил проверку).
    RecordOnly,
}

/// Итог кадра на GPU.
#[derive(Debug)]
pub struct GpuFrame {
    pub output: Vec<f32>,
    pub memory: TemporalMemory,
}

impl Bench {
    pub fn new(
        width: u32,
        height: u32,
        pattern: BayerPattern,
        precision: HistoryPrecision,
        variant: TemporalVariant,
        params: TemporalParams,
    ) -> Option<Self> {
        Self::with_shading(width, height, pattern, precision, variant, params, &Shading::NotApplied)
    }

    /// Сцена со смыслом плоскости `shading` (настоящая карта — обрезка и усиление меняются по кадру).
    pub fn with_shading(
        width: u32,
        height: u32,
        pattern: BayerPattern,
        precision: HistoryPrecision,
        variant: TemporalVariant,
        params: TemporalParams,
        shading: &Shading,
    ) -> Option<Self> {
        Self::with_ablation(
            width,
            height,
            pattern,
            precision,
            variant,
            params,
            shading,
            TemporalAblation::None,
        )
    }

    /// То же, но слой создан под опыт стенда `ablation` (`TemporalDenoiser::new_with_ablation`).
    #[allow(
        clippy::too_many_arguments,
        reason = "помощник тестов: все параметры сцены явно на месте вызова"
    )]
    pub fn with_ablation(
        width: u32,
        height: u32,
        pattern: BayerPattern,
        precision: HistoryPrecision,
        variant: TemporalVariant,
        params: TemporalParams,
        shading: &Shading,
        ablation: TemporalAblation,
    ) -> Option<Self> {
        let context = gpu_context_or_skip()?;
        let extent = vk::Extent2D { width, height };
        let layout = LAYOUTS.iter().find(|(known, _)| *known == pattern).unwrap().1;
        let geometry =
            PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
        let meaning = DetachedMeaning::with_shading(&context, pattern, extent, shading);
        let plane_bytes = u64::from(width) * u64::from(height) * 4;
        let plane = DeviceBuffer::new(&context, plane_bytes).unwrap();
        let scratch = DeviceBuffer::new(&context, plane_bytes).unwrap();
        let output = DeviceBuffer::new(&context, plane_bytes).unwrap();
        let denoiser = TemporalDenoiser::new_with_ablation(
            &context,
            &TemporalDenoiserConfig {
                extent,
                frame_slots: 2,
                precision,
                memory_form: MemoryForm::FrameFollowing,
                variant,
                params,
            },
            ablation,
        )
        .unwrap();
        Some(Self {
            context,
            extent,
            pattern,
            geometry,
            meaning,
            plane,
            scratch,
            output,
            denoiser,
            variant,
            params,
            precision,
            reference_ledger: MemoryLedger::new(),
            sequence: 0,
        })
    }

    pub fn default_check(width: u32, height: u32, precision: HistoryPrecision, limit: f32) -> Option<Self> {
        Self::new(
            width,
            height,
            BayerPattern::RGGB,
            precision,
            TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
            temporal_params(limit, HistorySampler::Bilinear),
        )
    }

    pub fn samples(&self) -> usize {
        self.geometry.sample_count()
    }

    /// Усиление отсчёта `g` (как его видит шейдер через смысл плоскости).
    pub fn gain(&self, x: u32, y: u32) -> f32 {
        self.meaning.meaning.facts().sample_gain(x, y)
    }

    pub fn gains(&self) -> GainPlane {
        let values: Vec<f32> = (0..self.extent.height)
            .flat_map(|y| (0..self.extent.width).map(move |x| (x, y)))
            .map(|(x, y)| self.gain(x, y))
            .collect();
        GainPlane::new(self.geometry, &values).unwrap()
    }

    /// Уровень обрезки отсчёта (как его видит шейдер: `plane_clip_level`).
    pub fn clip_level(&self, x: u32, y: u32) -> f32 {
        self.meaning.meaning.facts().clip_level(x, y)
    }

    /// Обрезка каждого отсчёта для эталона.
    pub fn clips(&self) -> ClipPlane {
        let levels: Vec<f32> = (0..self.extent.height)
            .flat_map(|y| (0..self.extent.width).map(move |x| (x, y)))
            .map(|(x, y)| self.clip_level(x, y))
            .collect();
        ClipPlane::new(self.geometry, &levels).unwrap()
    }

    /// Кадр «истина в линейных единицах × g + шум модели» по функции `linear(x, y)` (доля белого при g = 1),
    /// обрезанный сверху уровнем обрезки (как проход уровней), снизу НЕ обрезанный (инвариант 1).
    pub fn noisy_frame(&self, model: &NoiseModel, seed: u64, linear: impl Fn(u32, u32) -> f64) -> Vec<f32> {
        let mut noise = Noise::new(seed);
        let mut values = Vec::with_capacity(self.samples());
        for y in 0..self.extent.height {
            for x in 0..self.extent.width {
                let gain = f64::from(self.gain(x, y));
                let truth = linear(x, y) * gain;
                let variance = model
                    .variance_after_gain(
                        self.geometry.quad_position(x, y),
                        noise_model::NormalizedSignal::new(truth).unwrap(),
                        noise_model::AppliedGain::new(gain).unwrap(),
                    )
                    .value();
                let clip = f64::from(self.clip_level(x, y));
                values.push((truth + variance.sqrt() * noise.gaussian()).min(clip) as f32);
            }
        }
        values
    }

    /// Факты кадра с номером `sequence`.
    pub fn facts(
        &self,
        noise: NoiseThresholds,
        alignment: FrameAlignment,
        exposure: FrameExposure,
    ) -> TemporalFrameFacts {
        TemporalFrameFacts {
            stream: stream(),
            sequence: FrameSequence(self.sequence),
            noise,
            alignment,
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure,
        }
    }

    /// Прогнать кадр `values` через шов на GPU (факты — `facts`, номер — их номер). Плоскости раскладываются под режим,
    /// который слой объявил на этот кадр (как делает цепочка V4). Возвращает выход и память.
    pub fn run_gpu(&mut self, values: &[f32], facts: &TemporalFrameFacts) -> Result<GpuFrame, String> {
        self.denoiser.prepare_frame(facts);
        let access = self.denoiser.access();
        self.record_with_access(values, facts.sequence.0, access, StageCall::CheckThenRecord)
    }

    /// Записать кадр без `prepare_frame` (факты — какие уже поданы) и без `check`: путь владельца, пропустившего
    /// проверку, — отказ должен случиться в самой `record`.
    pub fn record_prepared(&mut self, values: &[f32], sequence: u64) -> Result<GpuFrame, String> {
        let access = self.denoiser.access();
        self.record_with_access(values, sequence, access, StageCall::RecordOnly)
    }

    /// Записать кадр с плоскостями, разложенными под `access` (не обязательно под режим слоя: проверка отказа).
    /// В режиме «чтение соседей» черновик и выход заранее залиты не-числом: невыписанный пиксель выхода виден.
    pub fn record_with_access(
        &mut self,
        values: &[f32],
        sequence: u64,
        access: MosaicStageAccess,
        call: StageCall,
    ) -> Result<GpuFrame, String> {
        self.plane.upload_blocking(&floats_to_bytes(values)).unwrap();
        let planes = match access {
            MosaicStageAccess::InPlace => MosaicStagePlanes::InPlace { mosaic: &self.plane },
            MosaicStageAccess::ReadNeighbours => {
                let garbage = vec![0xff_u8; values.len() * 4];
                self.scratch.upload_blocking(&garbage).unwrap();
                self.output.upload_blocking(&garbage).unwrap();
                MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                    input: &self.plane,
                    scratch: &self.scratch,
                    output: &self.output,
                })
            }
        };
        let frame = MosaicStageFrame {
            planes,
            extent: self.extent,
            pattern: self.pattern,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence,
            meaning: &self.meaning.meaning,
        };
        let denoiser = &mut self.denoiser;
        let result = run_one_shot_blocking(&self.context, |command_buffer| {
            let checked = match call {
                StageCall::CheckThenRecord => denoiser.check(&frame),
                StageCall::RecordOnly => Ok(()),
            };
            checked
                .and_then(|()| denoiser.record(command_buffer, &frame))
                .map_err(|error| GpuError::InvalidState {
                    what: error.to_string(),
                })
        });
        self.denoiser.release_slot_after_fence(0).unwrap();
        result.map_err(|error| error.to_string())?;
        let written = match access {
            MosaicStageAccess::InPlace => &self.plane,
            MosaicStageAccess::ReadNeighbours => &self.output,
        };
        let output = bytes_to_floats(&written.read_back_blocking().unwrap());
        Ok(GpuFrame {
            output,
            memory: self.read_memory(),
        })
    }

    /// Память слоя после последнего кадра, раскодированная в память эталона.
    pub fn read_memory(&self) -> TemporalMemory {
        let history = self.denoiser.latest_history().expect("память записана");
        let values = decode_values(&history.values.read_back_blocking().unwrap(), history.precision);
        let counts = decode_counts(&history.counts.read_back_blocking().unwrap());
        TemporalMemory::new(
            MosaicPlane::new(self.geometry, values).unwrap(),
            CountPlane::new(self.geometry, counts.iter().map(|count| count.frames).collect()).unwrap(),
            SaturationMap::new(self.geometry, counts.iter().map(|count| count.saturation).collect()).unwrap(),
        )
        .unwrap()
    }

    /// Эталон CPU того же кадра: учёт эталона решает по тем же фактам, рамка складывает с памятью `memory`.
    pub fn run_cpu(
        &mut self,
        values: &[f32],
        facts: &TemporalFrameFacts,
        memory: Option<&TemporalMemory>,
    ) -> FrameResult {
        // Тот же допуск, что у слоя: решения эталона и GPU обязаны совпасть.
        let decision = self.reference_ledger.decide(
            &denoise_model::FrameFacts {
                stream: &facts.stream,
                sequence: facts.sequence,
                noise: &facts.noise,
                alignment: &facts.alignment,
                exposure: facts.exposure,
            },
            self.params.alignment_tolerance,
        );
        let mosaic = MosaicPlane::new(self.geometry, values.to_vec()).unwrap();
        let gains = self.gains();
        let clips = self.clips();
        let input = FrameInput {
            mosaic: &mosaic,
            gains: &gains,
            clip: &clips,
        };
        self.variant.run_frame(&decision, input, memory, &self.params).unwrap()
    }

    /// Следующий номер кадра.
    pub fn advance(&mut self) {
        self.sequence += 1;
    }
}

pub fn floats_to_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_le_bytes()).collect()
}

pub fn bytes_to_floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

/// Метки насыщения памяти по строкам.
pub fn marks(memory: &TemporalMemory) -> Vec<SensorSaturation> {
    let geometry = memory.geometry();
    (0..geometry.height())
        .flat_map(|y| (0..geometry.width()).map(move |x| (x, y)))
        .map(|(x, y)| memory.saturation().saturation(x, y))
        .collect()
}

/// Среднее и дисперсия выборки.
pub fn mean_and_variance(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let collected: Vec<f64> = values.collect();
    let count = collected.len() as f64;
    let mean = collected.iter().sum::<f64>() / count;
    let variance = collected.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / (count - 1.0);
    (mean, variance)
}
