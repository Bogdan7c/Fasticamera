//! Сводка уровней первого прохода шумодава (flight-recorder 01a, стадия `front_levels`, решение FR22) на реальном GPU
//! (RADV, validation).
//!
//! Что доказываем (результат, а не вызов):
//! 1. **Картинка та же.** Близнец `fused_raw_*_hot_pack_*_summary` (сетки 4×4 и 16×16, заголовок «выключено») даёт
//!    побитово ту же очищенную мозаику и ту же статистику AWB, что обычный проход 1a — 1:1 и area-box × RAW10/RAW16 × AWB
//!    выключен/включён (все восемь SPIR-V близнецов шумодава исполняются под validation).
//! 2. **Числа те же, что у переднего прохода.** Уровневая часть прохода 1a и передний проход видоискателя — одна и та
//!    же работа над одной сценой: все пять полей по каждой зоне ТОЧНО равны сводке переднего прохода (она, в свою очередь,
//!    сверена с CPU-эталоном в `isp-vulkan/tests/viewfinder_front_summary_values.rs`).
//! 3. **Пайплайны.** `FusedDenoiser::new` близнецов не строит; запрос строит ровно двенадцать один раз.
//! 4. **Судьба сводки слота и отказы.** Кадр без сводки и откат отправки не оставляют чужих чисел; запрос без близнецов —
//!    отказ ДО того, как шумодав забрал факты кадра.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use denoise_model::anchored::AlignmentReference;
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{FrameAlignment, FusedSpatialMode, MemoryResetCause, NoiseCheckParams, TemporalParams};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame, TemporalFrameFacts,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::live_objects::LiveObjectKind;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::{SyntheticRaw10, SyntheticRaw16};
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};
use isp_model::cfa::BayerPattern;
use isp_model::params::IspParams;
use isp_model::statistics::{AwbStatistics, AwbStatisticsSettings, TileGrid};
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::viewfinder::front_pass::summary::{
    FRONT_LEVELS_SUMMARY_FIELD_NAMES, FrontLevelsCollect, FrontLevelsProducer, FrontSummary,
};
use isp_vulkan::viewfinder::front_pass::summary_pipelines::FrontLevelsTwinSet;
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, LargestMosaicConfig, PreviewGridPlan, PreviewResolutionPolicy,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry,
};
use support::preview_raw::{make_raw10_padded, read_cell_dn_as_mosaic};
use support::{exposure, noise_model, thresholds};

const SENSOR_W: u32 = 128;
const SENSOR_H: u32 = 96;
const FIELDS: usize = FRONT_LEVELS_SUMMARY_FIELD_NAMES.len();

/// Код сенсора сцены: насыщенный прямоугольник, ниже чёрного, яркий (после баланса белого выше потолка), фон.
fn scene_code(x: u32, y: u32) -> u16 {
    let inside = |x0: u32, x1: u32, y0: u32, y1: u32| x >= x0 && x < x1 && y >= y0 && y < y1;
    if inside(60, 120, 30, 70) {
        1023
    } else if inside(0, 28, 0, 28) {
        40
    } else if inside(4, 40, 50, 90) {
        700
    } else {
        300
    }
}

fn scene_samples() -> Vec<u16> {
    (0..SENSOR_W * SENSOR_H)
        .map(|index| scene_code(index % SENSOR_W, index / SENSOR_W))
        .collect()
}

/// Источник кадра (держит память GPU, пока жив).
enum Source {
    Raw10(SyntheticRaw10),
    Raw16(SyntheticRaw16),
}

impl Source {
    fn new(context: &GpuContext, raw16: bool) -> Self {
        let samples = scene_samples();
        if raw16 {
            Self::Raw16(SyntheticRaw16::new(context, SENSOR_W, SENSOR_H, &samples).unwrap())
        } else {
            Self::Raw10(make_raw10_padded(context, SENSOR_W, SENSOR_H, &samples))
        }
    }

    fn source(&self) -> MosaicSource {
        match self {
            Self::Raw10(raw) => raw.source(),
            Self::Raw16(raw) => raw.source(),
        }
    }
}

fn valid_area() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    }
}

fn plan_for(area_box: bool) -> PreviewGridPlan {
    let policy = if area_box {
        PreviewResolutionPolicy::ScreenSize {
            display_logical: vk::Extent2D { width: 45, height: 100 },
        }
    } else {
        PreviewResolutionPolicy::FullSensor
    };
    PreviewGridPlan::resolve(
        valid_area(),
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        policy,
    )
    .unwrap()
}

fn awb_settings() -> AwbStatisticsSettings {
    AwbStatisticsSettings {
        grid: TileGrid { columns: 4, rows: 3 },
        ..AwbStatisticsSettings::default()
    }
}

fn denoiser(
    context: &GpuContext,
    plan: &PreviewGridPlan,
    with_raw: bool,
) -> Result<FusedDenoiser, impl std::fmt::Debug> {
    FusedDenoiser::new(
        context,
        &FusedDenoiserConfig {
            extent: vk::Extent2D {
                width: plan.capacity_cells.width * 2,
                height: plan.capacity_cells.height * 2,
            },
            frame_slots: 2,
            hot_enabled: true,
            hot_params: HotPixelParams::default(),
            static_defect_map: None,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params: TemporalParams {
                limit: AccumulationLimit::new(8.0).unwrap(),
                sampler: HistorySampler::CatmullRom,
                saturation: SaturationLevel::DEFAULT,
                alignment_tolerance: AlignmentTolerance::DEFAULT,
            },
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            spatial_params: SpatialParams::default(),
            raw_support: with_raw.then_some(FusedRawConfig {
                awb_statistics: awb_settings(),
                lens_shading_map: LensShadingMapLimits::default(),
                largest_mosaic: LargestMosaicConfig {
                    width: SENSOR_W,
                    height: SENSOR_H,
                },
            }),
            // Профиль `ViewfinderRaw` требует raw_support; шумодав без прямого входа — полный профиль.
            pipeline_profile: if with_raw {
                FusedPipelineProfile::ViewfinderRaw
            } else {
                FusedPipelineProfile::All
            },
        },
    )
}

/// Что вернул один прогон.
struct Run {
    mosaic_bits: Vec<u32>,
    awb: Option<AwbStatistics>,
    summary: Option<FrontLevelsCollect>,
    readout_zones: Vec<[u64; FIELDS]>,
}

/// Стенд: шумодав на `ViewfinderRaw` + синтетический кадр.
struct Rig {
    context: GpuContext,
    gpu: FusedDenoiser,
    plan: PreviewGridPlan,
    params: IspParams,
    geometry: ViewfinderGeometry,
    source: Source,
    readout: SummaryReadout,
    sequence: u64,
}

impl Rig {
    fn new(context: &GpuContext, area_box: bool, raw16: bool) -> Self {
        let plan = plan_for(area_box);
        let gpu = denoiser(context, &plan, true).unwrap();
        let mut params = support::isp_params(BayerPattern::RGGB);
        params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
        Self {
            context: context.clone(),
            gpu,
            geometry: ViewfinderGeometry::from_crop(
                valid_area(),
                &ViewfinderCrop::FULL_SENSOR,
                SensorOrientation::Degrees90,
            )
            .unwrap(),
            plan,
            params,
            source: Source::new(context, raw16),
            readout: SummaryReadout::new(),
            sequence: 10,
        }
    }

    /// Готовит факты кадра (шумодав их забирает при записи).
    fn prepare(&mut self) -> usize {
        self.sequence += 1;
        self.gpu.prepare_frame(&TemporalFrameFacts {
            stream: support::stream(),
            sequence: FrameSequence(self.sequence),
            noise: thresholds(noise_model()),
            alignment: FrameAlignment::AssumedStatic,
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure: exposure(100),
        });
        (self.sequence as usize) % 2
    }

    /// Записывает кадр со сводкой `summary` (факты уже подготовлены), без сбора. Ошибка записи возвращается как есть.
    fn record(&mut self, slot: usize, summary: FrontSummary, awb: FrontPassAwbMode) -> Result<(), QualityError> {
        let source = self.source.source();
        let mut failure = None;
        let frame = FusedRawFrame {
            source: &source,
            params: &self.params,
            geometry: self.geometry,
            awb_mode: awb,
            frame_slot: slot,
            stream: StreamGeneration(1),
            sequence: self.sequence,
        };
        let (gpu, plan, context) = (&mut self.gpu, &self.plan, self.context.clone());
        run_one_shot_blocking(&context, |cmd| {
            source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            if let Err(error) = gpu.record_preview_raw_with_alignment_and_summary(cmd, &frame, plan, None, summary) {
                failure = Some(error);
            }
            source.record_release_for(&context, cmd, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        failure.map_or(Ok(()), Err)
    }

    /// Кадр целиком от чистой памяти (`reset`): факты, запись, fence, сбор, чтение мозаики.
    fn run(&mut self, summary: FrontSummary, awb: FrontPassAwbMode) -> Run {
        self.gpu.reset(MemoryResetCause::ModeChanged);
        let slot = self.prepare();
        self.record(slot, summary, awb).unwrap();
        let report = self.gpu.collect_raw_slot(slot).unwrap();
        let collected = match summary {
            FrontSummary::Off => None,
            _ => Some(self.gpu.collect_raw_levels_summary(slot, &mut self.readout).unwrap()),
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
        let readout_zones = match collected {
            Some(FrontLevelsCollect::Ready(info)) => zones_of(&self.readout, info.zone_map.zone_count()),
            _ => Vec::new(),
        };
        Run {
            mosaic_bits: mosaic.into_iter().map(f32::to_bits).collect(),
            awb: report.awb_statistics,
            summary: collected,
            readout_zones,
        }
    }
}

fn zones_of(readout: &SummaryReadout, zone_count: usize) -> Vec<[u64; FIELDS]> {
    (0..zone_count)
        .map(|zone| {
            let fields = readout.zone_fields(zone).unwrap();
            std::array::from_fn(|index| u64::from(fields[index]))
        })
        .collect()
}

fn grid(columns: u32, rows: u32) -> SummaryGrid {
    SummaryGrid::new(columns, rows).unwrap()
}

#[test]
fn summary_twins_write_the_same_mosaic_and_awb_as_the_plain_pass_for_every_mode_grid_and_header_state() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    for area_box in [false, true] {
        for raw16 in [false, true] {
            let mut rig = Rig::new(&context, area_box, raw16);
            rig.gpu.ensure_raw_levels_summary().unwrap();
            for awb in [FrontPassAwbMode::Skip, FrontPassAwbMode::Compute] {
                let name = format!("area_box={area_box} raw16={raw16} awb={awb:?}");
                let plain = rig.run(FrontSummary::Off, awb);
                assert!(plain.summary.is_none(), "{name}");
                assert!(
                    plain.mosaic_bits.iter().any(|&bits| bits != 0),
                    "{name}: мозаика не пуста"
                );
                for request in [
                    FrontSummary::Collect(grid(4, 4)),
                    FrontSummary::Collect(grid(16, 16)),
                    FrontSummary::VariantWithSummaryDisabled,
                ] {
                    let twin = rig.run(request, awb);
                    assert_eq!(
                        twin.mosaic_bits, plain.mosaic_bits,
                        "{name} {request:?}: очищенная мозаика близнеца обязана совпасть побитово"
                    );
                    assert_eq!(twin.awb, plain.awb, "{name} {request:?}: статистика AWB та же");
                    if request == FrontSummary::VariantWithSummaryDisabled {
                        assert_eq!(twin.summary, Some(FrontLevelsCollect::NothingPending), "{name}");
                    }
                }
            }
        }
    }
    support::assert_no_validation_errors(&context);
}

/// Сводка уровней переднего прохода той же сцены (для сверки чисел шумодава с ней).
fn front_pass_zones(context: &GpuContext, rig: &Rig, requested: SummaryGrid) -> (Vec<[u64; FIELDS]>, usize) {
    let mut front = ViewfinderFrontPass::new(
        context,
        &ViewfinderFrontPassConfig {
            frame_slots: 1,
            awb_statistics: awb_settings(),
            lens_shading_map: LensShadingMapLimits::default(),
            largest_mosaic: LargestMosaicConfig {
                width: SENSOR_W,
                height: SENSOR_H,
            },
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .unwrap();
    front.ensure_levels_summary().unwrap();
    let source = rig.source.source();
    let frame = ViewfinderFrontFrame {
        source: &source,
        params: &rig.params,
        geometry: rig.geometry,
        awb_mode: FrontPassAwbMode::Skip,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    run_one_shot_blocking(context, |cmd| {
        source.record_acquire_for(context, cmd, ConsumerStage::Compute);
        front
            .record_preview_grid_with_summary(cmd, &frame, &rig.plan, FrontSummary::Collect(requested))
            .unwrap();
        source.record_release_for(context, cmd, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    front.collect(0).unwrap();
    let mut readout = SummaryReadout::new();
    let FrontLevelsCollect::Ready(info) = front.collect_levels_summary(0, &mut readout).unwrap() else {
        panic!("передний проход обязан отдать сводку");
    };
    (
        zones_of(&readout, info.zone_map.zone_count()),
        info.zone_map.columns() as usize,
    )
}

#[test]
fn denoise_pack_summary_equals_the_front_pass_summary_of_the_same_scene_in_every_zone() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    for area_box in [false, true] {
        for raw16 in [false, true] {
            let mut rig = Rig::new(&context, area_box, raw16);
            rig.gpu.ensure_raw_levels_summary().unwrap();
            for requested in [grid(4, 4), grid(16, 16)] {
                let name = format!("area_box={area_box} raw16={raw16} {requested:?}");
                let run = rig.run(FrontSummary::Collect(requested), FrontPassAwbMode::Skip);
                let FrontLevelsCollect::Ready(info) = run.summary.unwrap() else {
                    panic!("{name}: сводка шумодава обязана быть собрана");
                };
                assert_eq!(
                    info.variant.name(),
                    if area_box {
                        "denoise_pack_area"
                    } else {
                        "denoise_pack_native"
                    },
                    "{name}"
                );
                assert_eq!(info.variant.producer, FrontLevelsProducer::DenoisePack);
                assert_eq!(info.unit.name(), "cell");
                let (front_zones, front_columns) = front_pass_zones(&context, &rig, requested);
                assert_eq!(
                    info.zone_map.columns() as usize,
                    front_columns,
                    "{name}: та же эффективная сетка"
                );
                assert_eq!(
                    run.readout_zones, front_zones,
                    "{name}: все поля по всем зонам равны сводке переднего прохода"
                );
                let total_clipped: u64 = run.readout_zones.iter().map(|zone| zone[0]).sum();
                assert!(total_clipped > 0, "{name}: насыщенный прямоугольник виден");
            }
        }
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn building_twins_adds_pipelines_once_and_grid_size_or_plain_frames_add_none() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects().count(LiveObjectKind::Pipeline);
    let mut rig = Rig::new(&context, true, false);
    let plain_built = context.live_objects().count(LiveObjectKind::Pipeline);
    assert_eq!(
        plain_built - baseline,
        20,
        "профиль ViewfinderRaw: ровно 20 пайплайнов, как до слоя сводки"
    );
    assert!(!rig.gpu.has_raw_levels_summary());
    rig.run(FrontSummary::Off, FrontPassAwbMode::Compute);
    assert_eq!(context.live_objects().count(LiveObjectKind::Pipeline), plain_built);
    rig.gpu.ensure_raw_levels_summary().unwrap();
    let with_twins = context.live_objects().count(LiveObjectKind::Pipeline);
    assert_eq!(
        with_twins - plain_built,
        2 * FrontLevelsTwinSet::PIPELINE_COUNT,
        "близнецы: два режима выборки × шесть пайплайнов"
    );
    rig.gpu.ensure_raw_levels_summary().unwrap();
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        with_twins,
        "идемпотентно"
    );
    for requested in [grid(4, 4), grid(16, 16), grid(8, 8)] {
        rig.run(FrontSummary::Collect(requested), FrontPassAwbMode::Compute);
        assert_eq!(
            context.live_objects().count(LiveObjectKind::Pipeline),
            with_twins,
            "смена сетки пайплайнов не добавляет"
        );
    }
    drop(rig);
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        baseline,
        "ничего не течёт"
    );
    support::assert_no_validation_errors(&context);
}

#[test]
fn pending_summary_never_leaks_into_a_frame_without_summary_or_after_a_rollback() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context, false, false);
    rig.gpu.ensure_raw_levels_summary().unwrap();

    // Записана, не собрана; повторная запись того же слота кадром без сводки её снимает.
    let slot_a = rig.prepare();
    rig.record(slot_a, FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip)
        .unwrap();
    rig.gpu.collect_raw_slot(slot_a).unwrap();
    let slot_b = rig.prepare();
    assert_ne!(slot_a, slot_b, "кадры идут по разным слотам кольца");
    rig.record(slot_b, FrontSummary::Off, FrontPassAwbMode::Skip).unwrap();
    rig.gpu.collect_raw_slot(slot_b).unwrap();
    let again = rig.prepare();
    assert_eq!(again, slot_a);
    rig.record(again, FrontSummary::Off, FrontPassAwbMode::Skip).unwrap();
    rig.gpu.collect_raw_slot(again).unwrap();
    assert_eq!(
        rig.gpu.collect_raw_levels_summary(slot_a, &mut rig.readout).unwrap(),
        FrontLevelsCollect::NothingPending,
        "кадр без сводки очистил слот"
    );
    assert!(
        rig.readout.zone_map().is_none(),
        "приёмник не тронут: нет ложной нулевой сводки"
    );

    // Откат отправки: ожидание слота снимается без чтения.
    rig.gpu.reset(MemoryResetCause::ModeChanged);
    let slot = rig.prepare();
    rig.record(slot, FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip)
        .unwrap();
    rig.gpu.note_frame_not_submitted();
    assert_eq!(
        rig.gpu.collect_raw_levels_summary(slot, &mut rig.readout).unwrap(),
        FrontLevelsCollect::NothingPending
    );
    support::assert_no_validation_errors(&context);
}

#[test]
fn requests_that_cannot_be_served_fail_with_distinct_errors_before_the_denoiser_takes_the_frame_facts() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context, false, false);
    // Запрос без близнецов — отказ конфигурации, а не молчаливый `Off`.
    for request in [
        FrontSummary::Collect(grid(4, 4)),
        FrontSummary::VariantWithSummaryDisabled,
    ] {
        let slot = rig.prepare();
        let error = rig.record(slot, request, FrontPassAwbMode::Skip).unwrap_err();
        assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
        // Факты кадра НЕ забраны: тот же кадр без сводки записывается без повторной подготовки.
        rig.record(slot, FrontSummary::Off, FrontPassAwbMode::Skip).unwrap();
        rig.gpu.collect_raw_slot(slot).unwrap();
    }
    assert!(rig.gpu.collect_raw_levels_summary(0, &mut rig.readout).is_err());
    let mut words = [0_u32; 1];
    assert!(
        rig.gpu
            .read_raw_levels_summary_accumulators_for_tests(0, &mut words)
            .is_err()
    );

    // Шумодав без прямого RAW-входа близнецов не имеет.
    let plan = plan_for(false);
    let mut without_raw = denoiser(&context, &plan, false).unwrap();
    let error = without_raw.ensure_raw_levels_summary().unwrap_err();
    assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    assert!(!without_raw.has_raw_levels_summary());
    support::assert_no_validation_errors(&context);
}

#[test]
fn disabled_header_variant_leaves_the_accumulators_zero() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = Rig::new(&context, false, true);
    rig.gpu.ensure_raw_levels_summary().unwrap();
    let real = rig.run(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip);
    assert!(
        real.readout_zones.iter().flatten().any(|&value| value > 0),
        "настоящая сводка ненулевая"
    );
    let disabled = rig.run(FrontSummary::VariantWithSummaryDisabled, FrontPassAwbMode::Skip);
    assert_eq!(disabled.summary, Some(FrontLevelsCollect::NothingPending));
    let slot = (rig.sequence as usize) % 2;
    let mut words = vec![u32::MAX; 16 * 16 * FIELDS];
    rig.gpu
        .read_raw_levels_summary_accumulators_for_tests(slot, &mut words)
        .unwrap();
    assert!(
        words.iter().all(|&word| word == 0),
        "накопители обнулены командой, шейдер их не тронул"
    );
    support::assert_no_validation_errors(&context);
}

/// Цена сборки близнецов уровней шумодава (12 пайплайнов) на ПК: в процессе с пустым кэшем пайплайнов («холодно») и во
/// втором шумодаве того же устройства («тёпло»: кэш пайплайнов устройства уже заполнен). Числа печатаются для отчёта
/// (`--nocapture`); проверяется, что близнецы действительно построены и вторая сборка не медленнее первой в разы.
#[test]
fn building_the_levels_twins_cost_is_measured_cold_and_warm() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut build_ms = Vec::new();
    for _ in 0..2 {
        let mut rig = Rig::new(&context, true, false);
        assert!(!rig.gpu.has_raw_levels_summary());
        let started = std::time::Instant::now();
        rig.gpu.ensure_raw_levels_summary().unwrap();
        build_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(rig.gpu.has_raw_levels_summary(), "близнецы построены");
    }
    println!(
        "denoise levels twins build ({} pipelines): cold {:.1} ms, warm {:.1} ms",
        2 * FrontLevelsTwinSet::PIPELINE_COUNT,
        build_ms[0],
        build_ms[1]
    );
    assert!(
        build_ms[1] <= build_ms[0] * 3.0 + 50.0,
        "тёплая сборка не может быть заметно дороже холодной: {build_ms:?}"
    );
    support::assert_no_validation_errors(&context);
}
