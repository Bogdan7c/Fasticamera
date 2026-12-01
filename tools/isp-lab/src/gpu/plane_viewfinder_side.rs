//! Сторона «видоискатель набора»: кадр камеры → передний проход (уровни, виньетирование, баланс в нормированную
//! плоскость) → цепочка стадий набора над плоскостью → видоискатель продукта, читающий плоскость (демозаик 2×2 и хвост
//! цвета). Так владелец видит кандидата шумодава таким, каким его покажет видоискатель (шаг 0 сессии 05), рядом со
//! слитым проходом продукта («до», [`super::viewfinder_side::ViewfinderSide`]).
//!
//! # Владение
//! * Сторона владеет передним проходом, своей цепочкой стадий (память стадий видоискателя отдельна от памяти той же
//!   стадии в качественном пути) и своим видоискателем. У каждого набора (A, B) — своя сторона.
//! * Передний проход держит запасные плоскости «чтения соседей» (`NeighbourStagePlanes::Reserved`): кандидат «зажим к
//!   окрестности» читает соседей текущего кадра.
//! * Один слот кадра: стенд отправляет кадр и дожидается его, прежде чем записать следующий.
//!
//! # Параметры
//! Передний проход и видоискатель из плоскости получают ОДНИ и те же параметры видоискателя (контракт
//! `ViewfinderIsp::record_from_plane`: белый точки и обрезка должны совпасть с писателем плоскости). Статистики AWB у
//! кадра плоскости нет: белое стенда — подсказки телефона (`frame_params`), статистика не нужна.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use gpu_vulkan::swapchain::config::DisplayColorSpace;
use isp_model::params::IspParams;
use isp_vulkan::quality::{
    MosaicStage, NeighbourStagePlanes, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig, QualityError, StreamGeneration,
};
use isp_vulkan::viewfinder::{
    IspStage, IspStageSet, OutputAllocation, ViewfinderError, ViewfinderGeometry, ViewfinderImage, ViewfinderIsp,
    ViewfinderIspConfig, ViewfinderPlaneFrame,
};
use lab_stages::{
    MemoryReset, MotionDemands, SettingsSet, StageChain, StageCreateError, StageFrameFacts, StageFrameOutcome,
    StageGpuSetup, StageId, StageMemoryState, StageRegistry,
};

/// Единственный слот кадра (стенд ждёт кадр перед следующим).
const FRAME_SLOT: usize = 0;
/// Цвет экрана стенда: монитор ПК (как у слитой стороны).
const LAB_DISPLAY: DisplayColorSpace = DisplayColorSpace::Srgb;

/// Ошибка стороны видоискателя набора.
#[derive(Debug, thiserror::Error)]
pub enum PlaneSideError {
    /// Передний проход или стадия над плоскостью отказали.
    #[error("видоискатель набора: передний проход: {0}")]
    Front(#[from] QualityError),
    /// Видоискатель из плоскости отказал.
    #[error("видоискатель набора: {0}")]
    Viewfinder(#[from] ViewfinderError),
    /// Стадия не создалась.
    #[error(transparent)]
    Stage(#[from] StageCreateError),
}

/// Кадр стороны: источник камеры и его место в потоке.
#[derive(Debug, Clone, Copy)]
pub struct PlaneSideFrame<'a> {
    /// Кадр камеры (уже забран для compute вызывающим).
    pub source: &'a MosaicSource,
    /// Параметры видоискателя кадра (одни для переднего прохода и видоискателя).
    pub params: &'a IspParams,
    /// Полезная область.
    pub valid_area: ValidArea,
    /// Поколение потока стенда.
    pub stream: StreamGeneration,
    /// Номер кадра камеры.
    pub sequence: u64,
}

/// Сторона видоискателя набора (см. модуль).
pub struct PlaneViewfinderSide {
    front: NormalizedPlaneFrontPass,
    chain: StageChain,
    isp: ViewfinderIsp,
    frame_number: u64,
}

impl PlaneViewfinderSide {
    /// Создаёт передний проход под полезную область `extent`, все стадии реестра и видоискатель с конфигом продукта.
    pub fn new(context: &GpuContext, extent: vk::Extent2D, registry: &StageRegistry) -> Result<Self, PlaneSideError> {
        let front = NormalizedPlaneFrontPass::new(
            context,
            extent,
            &NormalizedPlaneFrontPassConfig {
                frame_slots: 1,
                neighbour_stage_planes: NeighbourStagePlanes::Reserved,
                ..NormalizedPlaneFrontPassConfig::default()
            },
        )?;
        let chain = StageChain::new(
            &StageGpuSetup {
                context,
                extent,
                frame_slots: 1,
            },
            registry,
        )?;
        let isp = ViewfinderIsp::new(
            context,
            &ViewfinderIspConfig {
                frame_slots: 1,
                ..ViewfinderIspConfig::default()
            },
        )?;
        Ok(Self {
            front,
            chain,
            isp,
            frame_number: 0,
        })
    }

    /// Применяет набор настроек (включённость и ручки стадий).
    pub fn apply(&mut self, settings: &SettingsSet) {
        self.chain.apply(settings);
    }

    /// Сбрасывает память стадий.
    pub fn reset_memory(&mut self, reason: MemoryReset) {
        self.chain.reset_memory(reason);
    }

    /// Память стадий (для строки состояния окна).
    pub fn memory_states(&self) -> Vec<(StageId, StageMemoryState)> {
        self.chain.memory_states()
    }

    /// Ответы о движении, нужные стадиям в следующем кадре.
    pub fn motion_demands(&self) -> MotionDemands {
        self.chain.motion_demands()
    }

    /// Факты следующего кадра для стадий.
    pub fn prepare_stage_frame(&mut self, facts: &StageFrameFacts<'_>) {
        self.chain.prepare_frame(facts);
    }

    /// Что стадии сделали с последним кадром.
    pub fn stage_outcomes(&self) -> Vec<(StageId, StageFrameOutcome)> {
        self.chain.frame_outcomes()
    }

    /// Начала ли хоть одна стадия опорную память заново на последнем кадре.
    pub fn any_anchor_restarted_last_frame(&self) -> bool {
        self.chain.any_anchor_restarted_last_frame()
    }

    /// Записывает кадр: передний проход со стадиями (нет включённых — без шва) и видоискатель из плоскости. Вся
    /// полезная область, без поворота, все стадии хвоста продукта (без статистики AWB).
    pub fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &PlaneSideFrame<'_>,
    ) -> Result<(), PlaneSideError> {
        let plane = self.front.record_with_mosaic_stage(
            command_buffer,
            FRAME_SLOT,
            &NormalizedPlaneFrontInput {
                source: frame.source,
                params: frame.params,
                valid_area: frame.valid_area,
                stream: frame.stream,
                sequence: frame.sequence,
            },
            self.chain.slot(),
        )?;
        let rect = PixelRect {
            left: frame.valid_area.left,
            top: frame.valid_area.top,
            size: PixelSize::new(frame.valid_area.width, frame.valid_area.height),
        };
        self.frame_number += 1;
        self.isp.record_from_plane(
            command_buffer,
            &ViewfinderPlaneFrame {
                plane,
                params: frame.params,
                geometry: ViewfinderGeometry {
                    valid_area: rect,
                    crop: rect,
                    sensor_orientation: SensorOrientation::Degrees0,
                    allocation: OutputAllocation::Exact,
                },
                display_color_space: LAB_DISPLAY,
                stages: IspStageSet::ALL.without(IspStage::AwbStatistics),
                frame: BackdropFrameNumber(self.frame_number),
                frame_slot: FRAME_SLOT,
                // Картинку читает проход сборки окна (compute) в том же командном буфере.
                reader: ConsumerStage::Compute,
            },
        )?;
        Ok(())
    }

    /// Fence кадра сигнален: освобождает слоты переднего прохода и стадий, отдаёт время видоискателя в мс (`None` —
    /// метки не готовы или не поддержаны).
    pub fn collect(&mut self) -> Result<Option<f64>, PlaneSideError> {
        self.front.release_slot_after_fence(FRAME_SLOT)?;
        self.chain.release_slot_after_fence(FRAME_SLOT)?;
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
