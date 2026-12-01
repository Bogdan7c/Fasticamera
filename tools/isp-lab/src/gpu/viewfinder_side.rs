//! Сторона «видоискатель»: слитый проход видоискателя продукта (`ViewfinderIsp`) как есть.
//!
//! Стадий здесь нет: у слитого прохода нет промежуточной мозаики, в которую их можно вставить. Вид набора со
//! стадиями — `plane_viewfinder_side` (передний проход → стадии → видоискатель из плоскости). Ячейка 2×2 мозаики →
//! один пиксель, поэтому картинка вдвое меньше качественной по каждой стороне. Ориентация — как снято (без поворота сенсора), как у качественного пути.

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use gpu_vulkan::swapchain::config::DisplayColorSpace;
use isp_model::params::IspParams;
use isp_vulkan::viewfinder::{
    IspStageSet, OutputAllocation, ViewfinderError, ViewfinderFrame, ViewfinderGeometry, ViewfinderImage,
    ViewfinderIsp, ViewfinderIspConfig,
};

/// Единственный слот кадра (стенд ждёт кадр перед следующим).
const FRAME_SLOT: usize = 0;
/// Цвет экрана стенда: монитор ПК (на телефоне продукт рисует в Display P3).
const LAB_DISPLAY: DisplayColorSpace = DisplayColorSpace::Srgb;

/// Сторона видоискателя (см. модуль).
pub struct ViewfinderSide {
    isp: ViewfinderIsp,
    frame_number: u64,
}

impl ViewfinderSide {
    /// Создаёт слитый проход с конфигом продукта (один слот кадра).
    pub fn new(context: &GpuContext) -> Result<Self, ViewfinderError> {
        let config = ViewfinderIspConfig {
            frame_slots: 1,
            ..ViewfinderIspConfig::default()
        };
        Ok(Self {
            isp: ViewfinderIsp::new(context, &config)?,
            frame_number: 0,
        })
    }

    /// Записывает кадр: вся полезная область, без поворота, все стадии продукта.
    pub fn record(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        source: &MosaicSource,
        params: &IspParams,
        valid_area: ValidArea,
    ) -> Result<(), ViewfinderError> {
        let rect = PixelRect {
            left: valid_area.left,
            top: valid_area.top,
            size: PixelSize::new(valid_area.width, valid_area.height),
        };
        self.frame_number += 1;
        self.isp.record(
            command_buffer,
            &ViewfinderFrame {
                source,
                params,
                geometry: ViewfinderGeometry {
                    valid_area: rect,
                    crop: rect,
                    sensor_orientation: SensorOrientation::Degrees0,
                    allocation: OutputAllocation::Exact,
                },
                display_color_space: LAB_DISPLAY,
                stages: IspStageSet::ALL,
                frame: BackdropFrameNumber(self.frame_number),
                frame_slot: FRAME_SLOT,
                // Картинку читает проход сборки окна (compute) в том же командном буфере.
                reader: ConsumerStage::Compute,
            },
        )?;
        Ok(())
    }

    /// Fence кадра сигнален: время прохода в мс (`None` — метки не готовы или не поддержаны).
    pub fn collect(&mut self) -> Result<Option<f64>, ViewfinderError> {
        let report = self.isp.collect(FRAME_SLOT)?;
        Ok(match report.isp_gpu_time {
            gpu_vulkan::gpu_timing::TimestampCollect::Ready(spans) => Some(spans.total_ns as f64 / 1.0e6),
            _ => None,
        })
    }

    /// Картинка последнего кадра (`None` — ещё не записывался).
    pub fn image(&self) -> Option<&ViewfinderImage> {
        self.isp.image()
    }
}
