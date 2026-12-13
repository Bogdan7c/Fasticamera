//! Стенд GPU-тестов сводок стадий шумодава (flight-recorder 04): шумодав с прямым RAW-входом на продуктовом профиле
//! `ViewfinderRaw`, синтетические RAW-кадры с шумом по модели и чтение сводок по зонам.

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use denoise_model::anchored::AlignmentReference;
use denoise_model::preset::DenoisePreset;
use denoise_model::{FrameAlignment, FusedSpatialMode, MemoryResetCause};
use denoise_vulkan::{
    DenoiseSummaryCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest, DenoiseSummaryStage, FusedDenoiser,
    FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig, FusedRawFrame, GridChangePolicy,
    InlineAlignPatch, InlineAlignmentHook, InlineAlignmentStage, RawFrameSummaries, TemporalFrameFacts,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{record_overwrite_storage_word, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryZoneMap, UnitRect};
use isp_model::cfa::BayerPattern;
use isp_model::params::IspParams;
use isp_model::statistics::{AwbStatisticsSettings, TileGrid};
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, LargestMosaicConfig, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderGeometry,
};

use super::preview_raw::read_cell_dn_as_mosaic;
use super::{Noise, exposure, isp_params, noise_model, stream, thresholds};

/// Продуктовый пресет «Standard» (`device-profiles/denoise/06-bilateral-default.json`): ручки шумодава как в продукте.
const PRODUCT_PRESET_JSON: &str = include_str!("../../../../device-profiles/denoise/06-bilateral-default.json");

/// Коэффициенты шума кадров теста: дисперсия `shot · v + read` в нормированных единицах сенсора (как у `noise_model`).
const FRAME_SHOT: f64 = 1.0e-3;
const FRAME_READ: f64 = 4.0e-5;

/// Продуктовый пресет.
pub fn product_preset() -> DenoisePreset {
    DenoisePreset::from_json(PRODUCT_PRESET_JSON).expect("продуктовый пресет читается")
}

/// Настройка стенда.
#[derive(Clone, Copy)]
pub struct RigConfig {
    /// Размер сенсора, пиксели (кратно 4: RAW10 упаковывает по четыре).
    pub sensor: (u32, u32),
    /// Пространственный режим шумодава.
    pub spatial_mode: FusedSpatialMode,
    /// Включён ли слой горячих пикселей.
    pub hot_enabled: bool,
    /// Набор обычных пайплайнов: продукт — `ViewfinderRaw` (только Catmull–Rom), стенд — `All` (три выборки).
    pub profile: FusedPipelineProfile,
}

impl RigConfig {
    /// Продуктовое умолчание 1080p60: чистка цвета 3×3, горячие пиксели включены.
    pub fn product(sensor: (u32, u32)) -> Self {
        Self {
            sensor,
            spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes3x3,
            hot_enabled: true,
            profile: FusedPipelineProfile::ViewfinderRaw,
        }
    }
}

/// Итог одного кадра стенда.
pub struct Step {
    /// Очищенная мозаика (биты `f32`) — для сравнения «с близнецами / без».
    pub mosaic_bits: Vec<u32>,
    /// Что вернули сводки (`None` — кадр без запроса).
    pub summaries: Option<DenoiseSummaryCollect>,
    /// Итог кадра на стороне шумодава (рестарт / сложение / отказ).
    pub outcome: FusedOutcome,
}

/// Стенд: шумодав + параметры кадров + приёмники сводок.
pub struct SummaryRig {
    context: GpuContext,
    pub gpu: FusedDenoiser,
    pub readouts: DenoiseSummaryReadouts,
    params: IspParams,
    geometry: ViewfinderGeometry,
    plan: PreviewGridPlan,
    sensor: (u32, u32),
    sequence: u64,
    slots: usize,
}

fn valid_area(sensor: (u32, u32)) -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(sensor.0, sensor.1),
    }
}

fn plan_for(sensor: (u32, u32), crop: &ViewfinderCrop) -> PreviewGridPlan {
    PreviewGridPlan::resolve(
        valid_area(sensor),
        crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::FullSensor,
    )
    .unwrap()
}

impl SummaryRig {
    pub fn new(context: &GpuContext, config: RigConfig) -> Self {
        let preset = product_preset();
        let full = plan_for(config.sensor, &ViewfinderCrop::FULL_SENSOR);
        let gpu = FusedDenoiser::new(
            context,
            &FusedDenoiserConfig {
                extent: vk::Extent2D {
                    width: full.capacity_cells.width * 2,
                    height: full.capacity_cells.height * 2,
                },
                frame_slots: 2,
                hot_enabled: config.hot_enabled,
                hot_params: preset.hot_pixels,
                static_defect_map: None,
                temporal_knobs: preset.temporal_knobs,
                temporal_params: preset.temporal_params,
                spatial_mode: config.spatial_mode,
                spatial_params: preset.spatial_params,
                raw_support: Some(FusedRawConfig {
                    awb_statistics: AwbStatisticsSettings {
                        grid: TileGrid { columns: 4, rows: 3 },
                        ..AwbStatisticsSettings::default()
                    },
                    lens_shading_map: LensShadingMapLimits::default(),
                    largest_mosaic: LargestMosaicConfig {
                        width: config.sensor.0,
                        height: config.sensor.1,
                    },
                }),
                pipeline_profile: config.profile,
            },
        )
        .unwrap();
        let mut params = isp_params(BayerPattern::RGGB);
        params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
        Self {
            context: context.clone(),
            gpu,
            readouts: DenoiseSummaryReadouts::new(),
            geometry: ViewfinderGeometry::from_crop(
                valid_area(config.sensor),
                &ViewfinderCrop::FULL_SENSOR,
                SensorOrientation::Degrees90,
            )
            .unwrap(),
            plan: full,
            params,
            sensor: config.sensor,
            sequence: 100,
            slots: 2,
        }
    }

    /// Размер выхода в ячейках 2×2 (сетка превью текущего кадрирования).
    pub fn output_cells(&self) -> (u32, u32) {
        (self.plan.output_cells.width, self.plan.output_cells.height)
    }

    /// Меняет кадрирование (сетка превью другая → при `CarryHistory` память переносится в неё).
    pub fn set_crop(&mut self, crop: &ViewfinderCrop) {
        self.plan = plan_for(self.sensor, crop);
        self.geometry =
            ViewfinderGeometry::from_crop(valid_area(self.sensor), crop, SensorOrientation::Degrees90).unwrap();
    }

    /// Один кадр: факты → запись → fence → сбор отчёта слота → (по запросу) сбор сводок → мозаика.
    /// `samples` — коды сенсора кадра (`sensor.0 × sensor.1`).
    pub fn step(&mut self, samples: &[u16], request: DenoiseSummaryRequest) -> Step {
        self.try_step(samples, request).expect("кадр записан без отказа")
    }

    /// То же, но ошибку записи возвращает (отказ ДО записи команд).
    pub fn try_step(&mut self, samples: &[u16], request: DenoiseSummaryRequest) -> Result<Step, QualityError> {
        self.try_step_with_hook(samples, request, None)
    }

    /// Кадр со встроенным проходом между проходами 1 и 2 (как у GPU-решателя совмещения): хук может пропатчить `FusedFrame`.
    pub fn step_with_hook(
        &mut self,
        samples: &[u16],
        request: DenoiseSummaryRequest,
        hook: InlineAlignmentHook<'_>,
    ) -> Step {
        self.try_step_with_hook(samples, request, Some(hook))
            .expect("кадр записан без отказа")
    }

    fn try_step_with_hook(
        &mut self,
        samples: &[u16],
        request: DenoiseSummaryRequest,
        hook: Option<InlineAlignmentHook<'_>>,
    ) -> Result<Step, QualityError> {
        let slot = self.record_frame(samples, request, hook)?;
        self.finish_frame(slot, request)
    }

    /// Записывает кадр и дожидается GPU, НЕ собирая отчёт слота и сводки (тесты откатов и протечек ожидания).
    /// Возвращает слот кадра. Ошибка записи — отказ ДО записи команд.
    pub fn record_frame(
        &mut self,
        samples: &[u16],
        request: DenoiseSummaryRequest,
        hook: Option<InlineAlignmentHook<'_>>,
    ) -> Result<usize, QualityError> {
        self.sequence += 1;
        let slot = (self.sequence as usize) % self.slots;
        self.gpu.prepare_frame(&TemporalFrameFacts {
            stream: stream(),
            sequence: FrameSequence(self.sequence),
            noise: thresholds(noise_model()),
            alignment: FrameAlignment::AssumedStatic,
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure: exposure(100),
        });
        let source = SyntheticRaw16::new(&self.context, self.sensor.0, self.sensor.1, samples).unwrap();
        let raw_source = source.source();
        let frame = FusedRawFrame {
            source: &raw_source,
            params: &self.params,
            geometry: self.geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot: slot,
            stream: StreamGeneration(1),
            sequence: self.sequence,
        };
        let mut failure = None;
        let (gpu, plan, context) = (&mut self.gpu, &self.plan, self.context.clone());
        let summaries = RawFrameSummaries {
            denoise: request,
            ..RawFrameSummaries::NONE
        };
        let mut hook = hook;
        run_one_shot_blocking(&context, |cmd| {
            raw_source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            if let Err(error) = gpu.record_preview_raw_with_summaries(cmd, &frame, plan, hook.take(), summaries) {
                failure = Some(error);
            }
            raw_source.record_release_for(&context, cmd, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        failure.map_or(Ok(slot), Err)
    }

    /// После записи: отчёт слота → (по запросу) сводки → мозаика.
    pub fn finish_frame(&mut self, slot: usize, request: DenoiseSummaryRequest) -> Result<Step, QualityError> {
        self.gpu.collect_raw_slot(slot).unwrap();
        let collected = match request {
            DenoiseSummaryRequest::Off => None,
            DenoiseSummaryRequest::Collect(_) => Some(self.gpu.collect_denoise_summaries(slot, &mut self.readouts)?),
        };
        let out_extent = vk::Extent2D {
            width: self.plan.output_cells.width * 2,
            height: self.plan.output_cells.height * 2,
        };
        let mosaic = read_cell_dn_as_mosaic(
            self.gpu.current_cleaned_mosaic(),
            out_extent,
            self.plan.cell_image_origin_in_valid,
        );
        Ok(Step {
            mosaic_bits: mosaic.into_iter().map(f32::to_bits).collect(),
            summaries: collected,
            outcome: self.gpu.last_outcome().clone(),
        })
    }

    /// Запись кадра сцены с запросом сводок БЕЗ ожидания сбора: нужна, чтобы увидеть отказ записи (кадр черновой).
    pub fn try_step_for_test(&mut self, request: DenoiseSummaryRequest) -> Result<usize, QualityError> {
        let codes = noisy_frame(self.sensor, &self.params.clone(), self.sequence + 7000, |x, y| {
            0.2 + 0.0004 * x as f32 + 0.0003 * y as f32
        });
        self.record_frame(&codes, request, None)
    }

    /// Чистая память (следующий кадр — рестарт).
    pub fn reset_memory(&mut self) {
        self.gpu.reset(MemoryResetCause::ModeChanged);
    }

    /// Разрешает перенос памяти между сетками.
    pub fn carry_history_on_grid_change(&mut self, frames: f32) {
        self.gpu.set_grid_change_policy(GridChangePolicy::CarryHistory {
            carried: denoise_vulkan::CarriedFrames::new(frames).unwrap(),
        });
    }

    /// Параметры кадра (для генерации сцены в тех же уровнях).
    pub fn params(&self) -> &IspParams {
        &self.params
    }
}

/// Кадр сенсора: нормированный сигнал `clean(x, y)` + шум по модели (σ² = shot·v + read), коды 10 бит с чёрным 64.
pub fn noisy_frame(sensor: (u32, u32), params: &IspParams, seed: u64, clean: impl Fn(u32, u32) -> f32) -> Vec<u16> {
    let mut rng = Noise::new(seed);
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let mut codes = vec![0_u16; (sensor.0 * sensor.1) as usize];
    for y in 0..sensor.1 {
        for x in 0..sensor.0 {
            let value = f64::from(clean(x, y));
            let sigma = (FRAME_SHOT * value.max(0.0) + FRAME_READ).sqrt();
            let noisy = (value + sigma * rng.gaussian()) as f32;
            let channel_black = black[((y % 2) * 2 + (x % 2)) as usize];
            codes[(y * sensor.0 + x) as usize] = (noisy * (white - channel_black) + channel_black)
                .round()
                .clamp(0.0, 1023.0) as u16;
        }
    }
    codes
}

/// Поля сводки стадии по зонам (слова из приёмника) + карта зон.
pub struct ZoneTable {
    pub map: SummaryZoneMap,
    names: &'static [&'static str],
    fields: Vec<Vec<u32>>,
}

impl ZoneTable {
    /// Читает последнее чтение стадии из приёмников.
    pub fn read(readouts: &DenoiseSummaryReadouts, stage: DenoiseSummaryStage) -> Self {
        let readout = readouts.stage(stage);
        let map = *readout.zone_map().expect("сводка стадии прочитана");
        let fields = (0..map.zone_count())
            .map(|zone| readout.zone_fields(zone).unwrap().to_vec())
            .collect();
        Self {
            map,
            names: stage.field_names(),
            fields,
        }
    }

    /// Поле по имени, по зонам.
    pub fn field(&self, name: &str) -> Vec<u64> {
        let index = self
            .names
            .iter()
            .position(|candidate| *candidate == name)
            .expect("поле есть");
        self.fields.iter().map(|zone| u64::from(zone[index])).collect()
    }

    /// Итог поля по всем зонам.
    pub fn total(&self, name: &str) -> u64 {
        self.field(name).iter().sum()
    }

    /// Прямоугольники зон по порядку номеров (строки сверху вниз).
    pub fn rects(&self) -> Vec<UnitRect> {
        (0..self.map.rows())
            .flat_map(|row| (0..self.map.columns()).map(move |column| (column, row)))
            .map(|(column, row)| self.map.zone_rect(column, row).unwrap())
            .collect()
    }
}

/// Сетка зон.
pub fn grid(columns: u32, rows: u32) -> SummaryGrid {
    SummaryGrid::new(columns, rows).unwrap()
}

/// Запрос сводок всех стадий с сеткой.
pub fn collect(columns: u32, rows: u32) -> DenoiseSummaryRequest {
    DenoiseSummaryRequest::Collect(grid(columns, rows))
}

/// Сколько ячеек зоны `rect` удовлетворяют `predicate(cell_x, cell_y)`.
pub fn cells_in(rect: UnitRect, predicate: impl Fn(u32, u32) -> bool) -> u64 {
    let mut count = 0;
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            if predicate(x, y) {
                count += 1;
            }
        }
    }
    count
}

/// Хук, который делает то же, что GPU-решатель при откате `FallbackReset`: после записи CPU переписывает режим кадра в
/// `FusedFrame` на `mode` (`extent_and_flags.z`, третье слово первой строки блока). Нужен, чтобы проверить: шейдер
/// считает режим из того, что прочитал сам, а не из того, что решил CPU.
pub fn patch_frame_mode(
    context: &GpuContext,
    mode: u32,
) -> impl FnMut(&InlineAlignmentStage) -> Result<InlineAlignPatch, QualityError> {
    let context = context.clone();
    move |stage| {
        const EXTENT_AND_FLAGS_Z_BYTE: u64 = 8;
        record_overwrite_storage_word(
            &context,
            stage.command_buffer,
            stage.fused_frame_storage,
            EXTENT_AND_FLAGS_Z_BYTE,
            mode,
        )?;
        Ok(InlineAlignPatch::PatchedFusedFrame)
    }
}
