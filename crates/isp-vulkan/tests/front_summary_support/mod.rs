//! Стенд тестов сводки уровней переднего прохода (flight-recorder 01a, стадия `front_levels`): один постоянный
//! `ViewfinderFrontPass` на ячейковом выходе, один синтетический RAW; каждый прогон пишет кадр с выбранной
//! [`FrontSummary`] и возвращает картинку (ячейковый RGBA16F), статистику AWB и итог сбора сводки.
//!
//! Один и тот же вход гоняется несколькими способами (обычные пайплайны, близнец со сводкой, сетки 4×4 и 16×16,
//! заголовок «выключено»), и выходы сравниваются побитово.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    reason = "в тестах падение и есть способ сообщить о провале; каждый тест использует свою часть помощников"
)]

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::shader_summary::{SummaryReadout, SummaryZoneMap};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::front_pass::summary::{FrontLevelsCollect, FrontSummary};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderError,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry,
};

use crate::viewfinder_support::{GpuSource, RawFrame, SourceLayout, test_config};

/// Размер сенсора синтетической сцены, пиксели (кратен 4: RAW10).
pub const SENSOR_W: u32 = 128;
pub const SENSOR_H: u32 = 96;
/// Сенсорные коды сцены (зеркало `ParamsSpec::default`: чёрный 64, белый 1023).
pub const BLACK_CODE: u16 = 64;
pub const WHITE_CODE: u16 = 1023;

/// Полезная область сцены: весь кадр сенсора.
pub fn valid_area() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    }
}

/// Что вернул один прогон стенда.
pub struct FrontRun {
    /// Тексели ячейкового выхода (RGBA16F → `f32`), вся ёмкость картинки.
    pub texels: Vec<[f32; 4]>,
    /// Статистика AWB слота (если кадр её считал).
    pub awb: Option<AwbStatistics>,
    /// Итог сбора сводки; `None` — сбор не запрашивался (запрос `Off`).
    pub summary: Option<FrontLevelsCollect>,
}

impl FrontRun {
    /// Побитовое представление картинки (сравнение «та же картинка»).
    pub fn texel_bits(&self) -> Vec<u32> {
        self.texels.iter().flatten().map(|value| value.to_bits()).collect()
    }
}

/// Стенд.
pub struct FrontRig {
    context: GpuContext,
    pub front: ViewfinderFrontPass,
    pub plan: PreviewGridPlan,
    geometry: ViewfinderGeometry,
    pub params: IspParams,
    source: GpuSource,
    pub readout: SummaryReadout,
}

impl FrontRig {
    /// Стенд с группой `workgroup` ячеек и политикой превью `policy` (`FullSensor` — 1:1, `ScreenSize` — area-box).
    pub fn new(
        context: &GpuContext,
        raw: &RawFrame,
        layout: SourceLayout,
        params: IspParams,
        policy: PreviewResolutionPolicy,
        workgroup: (u32, u32),
    ) -> Self {
        let isp = test_config(isp_vulkan::viewfinder::ViewfinderStorageFormat::PreferTenBitUnorm);
        let front = ViewfinderFrontPass::new(
            context,
            &ViewfinderFrontPassConfig {
                frame_slots: 1,
                workgroup_size: isp_vulkan::viewfinder::WorkgroupSizeConfig {
                    x: workgroup.0,
                    y: workgroup.1,
                },
                awb_statistics: isp.awb_statistics,
                lens_shading_map: isp.lens_shading_map,
                largest_mosaic: isp.largest_mosaic,
                output_storage: FrontPassOutputStorage::CellImageDn,
                ..ViewfinderFrontPassConfig::default()
            },
        )
        .unwrap();
        let plan = PreviewGridPlan::resolve(
            valid_area(),
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees0,
            policy,
        )
        .unwrap();
        // Геометрия кадра — кадрирование на весь сенсор (как в паритетных тестах шумодава), а не `plan.isp_geometry`.
        let geometry =
            ViewfinderGeometry::from_crop(valid_area(), &ViewfinderCrop::FULL_SENSOR, SensorOrientation::Degrees0)
                .unwrap();
        Self {
            context: context.clone(),
            front,
            plan,
            geometry,
            params,
            source: GpuSource::new(context, raw, layout),
            readout: SummaryReadout::new(),
        }
    }

    /// Стенд на продуктовой группе 32×4 с обычными планами: `FullSensor` (1:1).
    pub fn native(context: &GpuContext, raw: &RawFrame, layout: SourceLayout, params: IspParams) -> Self {
        Self::new(
            context,
            raw,
            layout,
            params,
            PreviewResolutionPolicy::FullSensor,
            (32, 4),
        )
    }

    /// Стенд на продуктовой группе 32×4 с area-box уменьшением под маленький экран.
    pub fn area(context: &GpuContext, raw: &RawFrame, layout: SourceLayout, params: IspParams) -> Self {
        let policy = PreviewResolutionPolicy::ScreenSize {
            display_logical: ash::vk::Extent2D { width: 45, height: 100 },
        };
        Self::new(context, raw, layout, params, policy, (32, 4))
    }

    /// Один кадр с запросом `summary` и fence; сводку НЕ собирает (так проверяется судьба несобранной сводки).
    /// Ошибка записи возвращается как есть (команды не отправляются). Возвращает статистику AWB слота.
    pub fn record_frame(
        &mut self,
        summary: FrontSummary,
        awb_mode: FrontPassAwbMode,
    ) -> Result<Option<AwbStatistics>, ViewfinderError> {
        let context = self.context.clone();
        let source = self.source.source();
        let frame = ViewfinderFrontFrame {
            source: &source,
            params: &self.params,
            geometry: self.geometry,
            awb_mode,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 0,
        };
        let mut failure = None;
        let plan = &self.plan;
        let front = &mut self.front;
        run_one_shot_blocking(&context, |cb| {
            source.record_acquire_for(&context, cb, ConsumerStage::Compute);
            if let Err(error) = front.record_preview_grid_with_summary(cb, &frame, plan, summary) {
                failure = Some(error);
            }
            source.record_release_for(&context, cb, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(self.front.collect(0).unwrap().awb_statistics)
    }

    /// Читает ячейковый выход последнего кадра.
    pub fn read_texels(&self) -> Vec<[f32; 4]> {
        let CleanedMosaic::Ready(cleaned) = self.front.current_cleaned_mosaic() else {
            panic!("передний проход должен отдать CleanedMosaic::Ready");
        };
        let CleanedMosaicStorage::CellImageDn(cell_image) = cleaned.storage else {
            panic!("передний проход должен писать CellImageDn");
        };
        read_storage_image_rgba(
            cell_image.image(),
            StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
        )
        .unwrap()
    }

    /// Кадр целиком: запись, fence, сбор сводки (если запрошена), чтение картинки.
    pub fn run(&mut self, summary: FrontSummary, awb_mode: FrontPassAwbMode) -> FrontRun {
        let awb = self.record_frame(summary, awb_mode).unwrap();
        let collected = match summary {
            FrontSummary::Off => None,
            FrontSummary::Collect(_) | FrontSummary::VariantWithSummaryDisabled => {
                Some(self.front.collect_levels_summary(0, &mut self.readout).unwrap())
            }
        };
        FrontRun {
            texels: self.read_texels(),
            awb,
            summary: collected,
        }
    }

    /// Поля одной зоны последней собранной сводки.
    pub fn zone_fields(&self, zone: usize) -> Vec<u64> {
        self.readout
            .zone_fields(zone)
            .unwrap()
            .iter()
            .map(|&value| u64::from(value))
            .collect()
    }
}

/// Карта зон собранной сводки.
pub fn collected_map(run: &FrontRun) -> SummaryZoneMap {
    match run.summary {
        Some(FrontLevelsCollect::Ready(info)) => info.zone_map,
        other => panic!("сводка обязана быть собрана, а итог {other:?}"),
    }
}

/// Сцена «насыщенный прямоугольник + ниже чёрного + средний фон»: известные пересветы сенсора и значения ниже чёрного.
/// Координаты — пиксели сенсора, кратны 2 (ячейки 2×2 целиком).
pub struct RectangleScene {
    /// Насыщенный прямоугольник `[x0, x1) × [y0, y1)`: код белого.
    pub saturated: (u32, u32, u32, u32),
    /// Прямоугольник ниже чёрного: код `BELOW_BLACK_CODE`.
    pub dark: (u32, u32, u32, u32),
    /// Яркий, но не насыщенный прямоугольник: код `BRIGHT_CODE` (после баланса белого R/B-каналов упирается в потолок).
    pub bright: (u32, u32, u32, u32),
}

/// Код ниже чёрного сцены (чёрный 64): знаковое значение < 0.
pub const BELOW_BLACK_CODE: u16 = 40;
/// Код фона сцены: далеко от чёрного, белого и порога баланса белого.
pub const BACKGROUND_CODE: u16 = 300;
/// Код яркого прямоугольника: (700-64)/959 = 0,66; с усилением баланса белого > 1,5 на R/B выше потолка 1,0.
pub const BRIGHT_CODE: u16 = 700;

impl RectangleScene {
    pub fn standard() -> Self {
        Self {
            saturated: (60, 120, 30, 70),
            dark: (0, 28, 0, 28),
            bright: (4, 40, 50, 90),
        }
    }

    /// Код сенсора в пикселе `(x, y)`.
    pub fn code(&self, x: u32, y: u32) -> u16 {
        let inside = |(x0, x1, y0, y1): (u32, u32, u32, u32)| x >= x0 && x < x1 && y >= y0 && y < y1;
        if inside(self.saturated) {
            WHITE_CODE
        } else if inside(self.dark) {
            BELOW_BLACK_CODE
        } else if inside(self.bright) {
            BRIGHT_CODE
        } else {
            BACKGROUND_CODE
        }
    }

    pub fn raw_frame(&self, pattern: isp_model::cfa::BayerPattern) -> RawFrame {
        RawFrame::from_fn(SENSOR_W, SENSOR_H, pattern, |x, y, _| self.code(x, y))
    }
}
