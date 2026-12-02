//! Продуктовый передний проход видоискателя ([`ViewfinderFrontPass`], сессия 08).
//!
//! # Зачем
//! Делит прежний слитый проход видоискателя на уровне границы:
//! `RAW10/RAW16` → [`ViewfinderFrontPass`] (нормированная плоскость 2×2 со знаковыми значениями ниже чёрного,
//! `SignedBelowBlack`, DN87 + статистика AWB/AE по кадрированию) → [шов `MosaicStage` для шумодава] →
//! [`super::ViewfinderIsp::record_from_cleaned_mosaic`].
//!
//! # Постоянные пайплайны и смена камеры
//! Все 6 пайплайнов (`RAW10`/`RAW16` × без AWB / AWB `SingleTile` / AWB `General`) создаются ОДИН раз в
//! [`ViewfinderFrontPass::new`]: ни смена объектива (`valid_area`), ни зум (раскладка AWB), ни чередование
//! статистики AWB не вызывают компиляций посреди сессии. Буфер очищенной мозаики выделяется лениво под размер
//! полезной области; при смене объектива прежний буфер уходит в отложенное уничтожение после fence слота
//! (`collect`), без ожиданий GPU.

pub mod awb_layout;
mod uniforms;

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use isp_model::demosaic::DemosaicMethod;
use isp_model::params::{CURRENT_ISP_PARAMS_VERSION, IspParams};
use isp_model::statistics::{AwbStatistics, AwbStatisticsSettings};

use self::awb_layout::FrontPassAwbShape;
use self::uniforms::{FRONT_PASS_UNIFORM_BYTES, pack_front_uniforms};
use super::awb_group_layout::AwbGroupLayout;
use super::config::{LargestMosaicConfig, MAX_FRAME_SLOTS, WorkgroupSizeConfig};
use super::error::ViewfinderError;
use super::geometry::{CheckedGeometry, ViewfinderGeometry, check_geometry};
use super::retirement::{RecordSerial, RetirementQueue};
use super::statistics::AwbTileBuffers;
use crate::lens_shading_map::{LensShadingMapBuffer, LensShadingMapLimits};
use crate::normalized_plane::{CleanedMosaic, CleanedMosaicFrame, NormalizedMosaicPlane};
use crate::plane_meaning::{PlaneMeaningFacts, PlaneMeaningSlots};
use crate::quality::input::source_addressing;
use crate::quality::mosaic_stage::{
    LevelsTarget, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, MosaicStageSlot, NeighbourPlanes, StageRoute,
};
use crate::quality::{NeighbourStagePlanes, QualityError, StreamGeneration};
use crate::shaders::blobs;

const TIMESTAMP_POINTS: [&str; 2] = ["front-start", "front-end"];
const POINT_START: usize = 0;
const POINT_END: usize = 1;
const AWB_LAYOUT_CONSTANT_ID: u32 = 2;

/// Нужно ли переднему проходу считать статистику AWB/AE на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontPassAwbMode {
    /// Статистика в этом кадре не считается (расписание пропускает кадр или она выключена).
    Skip,
    /// Статистика считается по кадрированию в том же проходе, по значениям ДО виньетирования/отрицательных.
    Compute,
}

/// Конфигурация продуктового переднего прохода.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewfinderFrontPassConfig {
    /// Слотов кадров в полёте (совпадает со слотами кольца показа).
    pub frame_slots: usize,
    /// Размер рабочей группы в ячейках 2×2 (по умолчанию 32×4 = 128 нитей).
    pub workgroup_size: WorkgroupSizeConfig,
    /// Сетка и пороги статистики AWB.
    pub awb_statistics: AwbStatisticsSettings,
    /// Пределы карты виньетирования.
    pub lens_shading_map: LensShadingMapLimits,
    /// Наибольший кадр для проверки переполнения сумм AWB при запуске.
    pub largest_mosaic: LargestMosaicConfig,
    /// Выделять ли запасные плоскости для стадий режима `ReadNeighbours` (шумодав).
    pub neighbour_stage_planes: NeighbourStagePlanes,
}

impl Default for ViewfinderFrontPassConfig {
    fn default() -> Self {
        Self {
            frame_slots: 2,
            // 32×4: 128 нитей вдоль строк сенсора (слитное чтение RAW10/плоскости), кратно 64-нитевой волне Adreno,
            // целиком укладывается в одну плитку 64×64 AWB на полном кадре и 2× зуме.
            workgroup_size: WorkgroupSizeConfig { x: 32, y: 4 },
            awb_statistics: AwbStatisticsSettings::default(),
            lens_shading_map: LensShadingMapLimits::default(),
            largest_mosaic: LargestMosaicConfig::default(),
            neighbour_stage_planes: NeighbourStagePlanes::NotReserved,
        }
    }
}

impl ViewfinderFrontPassConfig {
    /// Проверяет конфиг до создания объектов Vulkan.
    pub fn validate(&self) -> Result<(), ViewfinderError> {
        let invalid = |what: String| Err(ViewfinderError::InvalidConfig { what });
        if self.frame_slots == 0 || self.frame_slots > MAX_FRAME_SLOTS {
            return invalid(format!("frame_slots {} вне 1..={MAX_FRAME_SLOTS}", self.frame_slots));
        }
        let WorkgroupSizeConfig { x, y } = self.workgroup_size;
        let invocations = u64::from(x) * u64::from(y);
        if x == 0 || y == 0 || invocations > u64::from(super::config::MAX_WORKGROUP_INVOCATIONS) {
            return invalid(format!(
                "рабочая группа переднего прохода {x}x{y}: нужно x, y > 0 и x·y ≤ {}",
                super::config::MAX_WORKGROUP_INVOCATIONS
            ));
        }
        self.lens_shading_map.validate()?;
        let settings = self.awb_statistics;
        if settings.grid.columns == 0 || settings.grid.rows == 0 {
            return invalid(format!("пустая сетка статистики AWB {:?}", settings.grid));
        }
        let threshold = settings.saturation_threshold;
        if !(threshold.is_finite() && threshold > 0.0 && threshold <= 1.0) {
            return invalid(format!("порог пересвета AWB {threshold} вне (0, 1]"));
        }
        settings.check_for_mosaic(PixelSize::new(self.largest_mosaic.width, self.largest_mosaic.height))?;
        Ok(())
    }

    fn local_size(&self) -> Result<LocalSize, ViewfinderError> {
        Ok(LocalSize::new(self.workgroup_size.x, self.workgroup_size.y)?)
    }
}

/// Вход одного кадра для переднего прохода.
#[derive(Debug, Clone, Copy)]
pub struct ViewfinderFrontFrame<'a> {
    /// Кадр камеры, уже забранный для `ConsumerStage::Compute`.
    pub source: &'a MosaicSource,
    /// Параметры ISP кадра (уровни, баланс белого, политика белого, виньетирование).
    pub params: &'a IspParams,
    /// Полезная область и кадрирование (для статистики AWB).
    pub geometry: ViewfinderGeometry,
    /// Считать ли статистику AWB/AE в этом кадре.
    pub awb_mode: FrontPassAwbMode,
    /// Слот кадра.
    pub frame_slot: usize,
    /// Поколение потока камеры.
    pub stream: StreamGeneration,
    /// Порядковый номер кадра потока.
    pub sequence: u64,
}

/// Итоги слота переднего прохода после fence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontPassSlotReport {
    /// Время переднего прохода (и стадии, если она была) на GPU.
    pub front_gpu_time: TimestampCollect,
    /// Статистика AWB/AE, если она считалась в этом слоте.
    pub awb_statistics: Option<AwbStatistics>,
}

#[derive(Debug, Clone, Copy, Default)]
struct FrontSlotState {
    last_record: Option<RecordSerial>,
    awb_pending: bool,
}

#[derive(Debug, Clone, Copy)]
struct WrittenPlane {
    stream: StreamGeneration,
    sequence: u64,
}

struct ReservedNeighbourBuffers {
    input: DeviceBuffer,
    scratch: DeviceBuffer,
}

struct AllocatedFrontPlane {
    plane: DeviceBuffer,
    neighbour_planes: Option<ReservedNeighbourBuffers>,
    extent: vk::Extent2D,
    last_written: Option<WrittenPlane>,
}

impl AllocatedFrontPlane {
    fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        neighbour_policy: NeighbourStagePlanes,
    ) -> Result<Self, ViewfinderError> {
        let bytes = NormalizedMosaicPlane::bytes_for(extent);
        let plane = DeviceBuffer::new(context, bytes)?;
        let neighbour_planes = match neighbour_policy {
            NeighbourStagePlanes::NotReserved => None,
            NeighbourStagePlanes::Reserved => Some(ReservedNeighbourBuffers {
                input: DeviceBuffer::new(context, bytes)?,
                scratch: DeviceBuffer::new(context, bytes)?,
            }),
        };
        Ok(Self {
            plane,
            neighbour_planes,
            extent,
            last_written: None,
        })
    }

    fn total_bytes(&self) -> u64 {
        let neighbour_bytes = self
            .neighbour_planes
            .as_ref()
            .map_or(0, |n| n.input.size_bytes() + n.scratch.size_bytes());
        self.plane.size_bytes() + neighbour_bytes
    }

    fn stage_planes(&self, route: StageRoute) -> Result<Option<MosaicStagePlanes<'_>>, ViewfinderError> {
        match route {
            StageRoute::NoStage => Ok(None),
            StageRoute::Stage(MosaicStageAccess::InPlace) => {
                Ok(Some(MosaicStagePlanes::InPlace { mosaic: &self.plane }))
            }
            StageRoute::Stage(MosaicStageAccess::ReadNeighbours) => {
                let reserved = self
                    .neighbour_planes
                    .as_ref()
                    .ok_or_else(|| ViewfinderError::InvalidConfig {
                        what: "стадия «чтение соседей» без выделенных запасных плоскостей".to_owned(),
                    })?;
                Ok(Some(MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                    input: &reserved.input,
                    scratch: &reserved.scratch,
                    output: &self.plane,
                })))
            }
        }
    }
}

struct FrontPassPipelines {
    raw10: ComputePipeline,
    raw16: ComputePipeline,
    raw10_awb_single: ComputePipeline,
    raw10_awb_general: ComputePipeline,
    raw16_awb_single: ComputePipeline,
    raw16_awb_general: ComputePipeline,
}

impl FrontPassPipelines {
    fn new(context: &GpuContext, local: LocalSize, frame_slots: usize) -> Result<Self, ViewfinderError> {
        let make = |label: &'static str,
                    spirv: &'static [u8],
                    source: BindingKind,
                    awb_layout: Option<AwbGroupLayout>|
         -> Result<ComputePipeline, ViewfinderError> {
            let mut bindings = vec![
                source,
                BindingKind::UniformBuffer,
                BindingKind::ReadWriteStorageBuffer,
                BindingKind::ReadOnlyStorageBuffer,
            ];
            let mut spec = vec![
                SpecializationConstant {
                    constant_id: 0,
                    value: local.x.get(),
                },
                SpecializationConstant {
                    constant_id: 1,
                    value: local.y.get(),
                },
            ];
            if let Some(layout) = awb_layout {
                bindings.push(BindingKind::ReadWriteStorageBuffer);
                spec.push(SpecializationConstant {
                    constant_id: AWB_LAYOUT_CONSTANT_ID,
                    value: layout.specialization_value(),
                });
            }
            Ok(ComputePipeline::new(
                context,
                &ComputePipelineDesc {
                    label,
                    spirv,
                    bindings: &bindings,
                    push_constant_bytes: 0,
                    specialization: &spec,
                    frame_slots,
                },
            )?)
        };
        Ok(Self {
            raw10: make(
                "isp-vf-front-raw10",
                blobs::VIEWFINDER_FRONT_RAW10_COMP,
                BindingKind::ReadOnlyStorageBuffer,
                None,
            )?,
            raw16: make(
                "isp-vf-front-raw16",
                blobs::VIEWFINDER_FRONT_RAW16_COMP,
                BindingKind::SampledImage,
                None,
            )?,
            raw10_awb_single: make(
                "isp-vf-front-raw10-awb-single",
                blobs::VIEWFINDER_FRONT_RAW10_AWB_COMP,
                BindingKind::ReadOnlyStorageBuffer,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw10_awb_general: make(
                "isp-vf-front-raw10-awb-general",
                blobs::VIEWFINDER_FRONT_RAW10_AWB_COMP,
                BindingKind::ReadOnlyStorageBuffer,
                Some(AwbGroupLayout::General),
            )?,
            raw16_awb_single: make(
                "isp-vf-front-raw16-awb-single",
                blobs::VIEWFINDER_FRONT_RAW16_AWB_COMP,
                BindingKind::SampledImage,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw16_awb_general: make(
                "isp-vf-front-raw16-awb-general",
                blobs::VIEWFINDER_FRONT_RAW16_AWB_COMP,
                BindingKind::SampledImage,
                Some(AwbGroupLayout::General),
            )?,
        })
    }

    fn select(&self, source: &MosaicSource, awb: FrontPassAwbMode, layout: AwbGroupLayout) -> &ComputePipeline {
        match (source, awb, layout) {
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Skip, _) => &self.raw10,
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Skip, _) => &self.raw16,
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &self.raw10_awb_single
            }
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &self.raw10_awb_general
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &self.raw16_awb_single
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &self.raw16_awb_general
            }
        }
    }

    fn select_mut(
        &mut self,
        source: &MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
    ) -> &mut ComputePipeline {
        match (source, awb, layout) {
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Skip, _) => &mut self.raw10,
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Skip, _) => &mut self.raw16,
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &mut self.raw10_awb_single
            }
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &mut self.raw10_awb_general
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &mut self.raw16_awb_single
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &mut self.raw16_awb_general
            }
        }
    }

    fn release_slot_after_fence(&self, slot: usize) -> Result<(), ViewfinderError> {
        for pipeline in [
            &self.raw10,
            &self.raw16,
            &self.raw10_awb_single,
            &self.raw10_awb_general,
            &self.raw16_awb_single,
            &self.raw16_awb_general,
        ] {
            pipeline.release_slot_after_fence(slot)?;
        }
        Ok(())
    }
}

/// Продуктовый передний проход видоискателя (см. модуль).
pub struct ViewfinderFrontPass {
    // Порядок полей = порядок уничтожения: пайплайны раньше буферов!
    pipelines: FrontPassPipelines,
    active_plane: Option<AllocatedFrontPlane>,
    retired_planes: RetirementQueue<AllocatedFrontPlane>,
    uniform_buffers: Vec<HostBuffer>,
    lens_shading_maps: Vec<LensShadingMapBuffer>,
    plane_meaning: PlaneMeaningSlots,
    awb_buffers: AwbTileBuffers,
    timestamps: GpuTimestamps,
    slots: Vec<FrontSlotState>,
    next_serial: RecordSerial,
    config: ViewfinderFrontPassConfig,
    local_size: LocalSize,
    context: GpuContext,
}

impl std::fmt::Debug for ViewfinderFrontPass {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ViewfinderFrontPass")
            .field("active_extent", &self.active_plane.as_ref().map(|p| p.extent))
            .field("next_serial", &self.next_serial)
            .finish()
    }
}

impl ViewfinderFrontPass {
    /// Создаёт передний проход и компилирует все 6 его пайплайнов заранее (0 компиляций в кадре).
    pub fn new(context: &GpuContext, config: &ViewfinderFrontPassConfig) -> Result<Self, ViewfinderError> {
        config.validate()?;
        let local_size = config.local_size()?;
        local_size.validate_for_device(context)?;
        let slots = config.frame_slots;
        let uniform_buffers = (0..slots)
            .map(|_| HostBuffer::new(context, FRONT_PASS_UNIFORM_BYTES, HostBufferUsage::UniformParameters))
            .collect::<Result<Vec<_>, _>>()?;
        let lens_shading_maps = (0..slots)
            .map(|_| LensShadingMapBuffer::new(context, config.lens_shading_map))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            pipelines: FrontPassPipelines::new(context, local_size, slots)?,
            active_plane: None,
            retired_planes: RetirementQueue::default(),
            uniform_buffers,
            lens_shading_maps,
            plane_meaning: PlaneMeaningSlots::new(context, slots).map_err(map_quality_error)?,
            awb_buffers: AwbTileBuffers::new(context, slots, config.awb_statistics.grid)?,
            timestamps: GpuTimestamps::new(context, slots, &TIMESTAMP_POINTS)?,
            slots: vec![FrontSlotState::default(); slots],
            next_serial: RecordSerial(0),
            config: *config,
            local_size,
            context: context.clone(),
        })
    }

    /// Текущая очищенная мозаика (`Absent`, `NotReady` или `Ready`).
    pub fn current_cleaned_mosaic(&self) -> CleanedMosaic<'_> {
        let Some(active) = self.active_plane.as_ref() else {
            return CleanedMosaic::Absent;
        };
        let Some(written) = active.last_written else {
            return CleanedMosaic::NotReady;
        };
        CleanedMosaic::Ready(CleanedMosaicFrame {
            plane: NormalizedMosaicPlane::new(&active.plane, active.extent),
            stream: written.stream,
            sequence: written.sequence,
        })
    }

    /// Память GPU активной плоскости переднего прохода (с запасными плоскостями стадии, если они зарезервированы).
    pub fn plane_memory_bytes(&self) -> u64 {
        self.active_plane.as_ref().map_or(0, AllocatedFrontPlane::total_bytes)
    }

    /// Сколько старых плоскостей (после смены объектива) ждут завершения GPU.
    pub fn retired_planes_count(&self) -> usize {
        self.retired_planes.len()
    }

    /// Сбрасывает готовность плоскости при уходе потока (смена камеры / остановка потока):
    /// протухшая плоскость не может быть прочитана следующим потоком.
    pub fn invalidate_plane(&mut self) {
        if let Some(active) = self.active_plane.as_mut() {
            active.last_written = None;
        }
    }

    /// Сигнал «записанный в `frame_slot` кадр НЕ был отправлен на GPU» (бэклог № 27):
    /// снимает ожидание AWB слота и помечает плоскость неготовностью.
    pub fn note_frame_not_submitted(&mut self, frame_slot: usize) {
        if let Some(slot) = self.slots.get_mut(frame_slot) {
            slot.awb_pending = false;
        }
        self.invalidate_plane();
    }

    /// Записывает передний проход (и опциональную стадию шумодава) без промежуточных ожиданий GPU.
    /// Все проверки выполняются до мутации слота и записи команд.
    pub fn record_with_mosaic_stage(
        &mut self,
        command_buffer: vk::CommandBuffer,
        input: &ViewfinderFrontFrame<'_>,
        mut mosaic_stage: MosaicStageSlot<'_>,
    ) -> Result<CleanedMosaic<'_>, ViewfinderError> {
        // --- Фаза 1: чистые проверки без изменения состояния слота и буферов ---
        let slot = self.check_slot(input.frame_slot)?;
        check_front_params(input.params)?;
        let checked_geometry = check_geometry(&input.geometry, input.source)?;
        let valid_area_rect = input.geometry.valid_area;
        let valid_area = ValidArea {
            left: valid_area_rect.left,
            top: valid_area_rect.top,
            width: valid_area_rect.size.width,
            height: valid_area_rect.size.height,
        };
        let valid_extent = vk::Extent2D {
            width: valid_area.width,
            height: valid_area.height,
        };
        let addressing = source_addressing(input.source, valid_area, valid_extent).map_err(map_quality_error)?;
        if input.awb_mode == FrontPassAwbMode::Compute {
            self.config
                .awb_statistics
                .check_for_mosaic(checked_geometry.crop.size)?;
        }
        let route = StageRoute::for_slot(&mosaic_stage);
        if route.levels_target() == LevelsTarget::NeighbourStageInput
            && self.config.neighbour_stage_planes == NeighbourStagePlanes::NotReserved
        {
            return Err(ViewfinderError::InvalidConfig {
                what: "стадия «чтение соседей» требует NeighbourStagePlanes::Reserved".to_owned(),
            });
        }
        self.lens_shading_maps[slot].check(&input.params.lens_shading, valid_area_rect.size)?;

        let awb_layout = self.awb_layout_for(input.awb_mode, &checked_geometry);
        let groups = WorkgroupCount::covering(valid_extent.width / 2, valid_extent.height / 2, self.local_size);
        self.pipelines
            .select(input.source, input.awb_mode, awb_layout)
            .check_dispatch_shape(0, groups)?;

        // Ленивое выделение / пересоздание плоскости (пока локально, не ломая старую до проверки стадии).
        let needs_new_plane = self.active_plane.as_ref().is_none_or(|p| p.extent != valid_extent);
        let mut candidate_plane = if needs_new_plane {
            Some(AllocatedFrontPlane::new(
                &self.context,
                valid_extent,
                self.config.neighbour_stage_planes,
            )?)
        } else {
            None
        };
        let target_plane_ref =
            candidate_plane
                .as_ref()
                .or(self.active_plane.as_ref())
                .ok_or_else(|| ViewfinderError::InvalidConfig {
                    what: "внутренняя ошибка: плоскость переднего прохода не подготовлена".to_owned(),
                })?;

        let shading_binding_preview = self.lens_shading_maps[slot].binding();
        let meaning = match &mosaic_stage {
            MosaicStageSlot::Empty => None,
            MosaicStageSlot::Stage(_) => Some(
                self.plane_meaning
                    .preview(
                        slot,
                        PlaneMeaningFacts::for_viewfinder_front_pass(input.params, valid_extent),
                        shading_binding_preview,
                    )
                    .map_err(map_quality_error)?,
            ),
        };
        if let (MosaicStageSlot::Stage(stage), Some(meaning)) = (&mosaic_stage, &meaning)
            && let Some(planes) = target_plane_ref.stage_planes(route)?
        {
            let stage_frame = MosaicStageFrame {
                planes,
                extent: valid_extent,
                pattern: input.params.pattern,
                frame_slot: slot,
                stream: input.stream,
                sequence: input.sequence,
                meaning,
            };
            stage.check(&stage_frame).map_err(map_quality_error)?;
        }

        // --- Фаза 2: проверки пройдены — закрепляем плоскость, пишем буферы и привязки ---
        let serial = self.next_serial;
        if let Some(new_plane) = candidate_plane.take()
            && let Some(old_plane) = self.active_plane.replace(new_plane)
        {
            self.retired_planes.retire(old_plane, serial);
        }
        let uniform_bytes = pack_front_uniforms(
            input.params,
            &checked_geometry,
            addressing.row_stride_bytes,
            &self.config.awb_statistics,
        );
        self.uniform_buffers[slot].write_bytes(0, &uniform_bytes)?;
        self.lens_shading_maps[slot].prepare(&input.params.lens_shading, valid_area_rect.size)?;
        let shading_binding = self.lens_shading_maps[slot].binding();
        if let Some(meaning) = &meaning {
            self.plane_meaning
                .write_prepared(slot, meaning)
                .map_err(map_quality_error)?;
        }

        let awb_buffer_binding = self.awb_buffers.slot(slot)?.binding();
        let uniform_binding = self.uniform_buffers[slot].binding();
        let levels_target_binding = {
            let active = self
                .active_plane
                .as_ref()
                .ok_or_else(|| ViewfinderError::InvalidConfig {
                    what: "плоскость переднего прохода отсутствует".to_owned(),
                })?;
            match route.levels_target() {
                LevelsTarget::FinalPlane => active.plane.read_write_binding(),
                LevelsTarget::NeighbourStageInput => active
                    .neighbour_planes
                    .as_ref()
                    .ok_or_else(|| ViewfinderError::InvalidConfig {
                        what: "запасные плоскости стадии не выделены".to_owned(),
                    })?
                    .input
                    .read_write_binding(),
            }
        };

        let mut writes = vec![
            BindingWrite {
                binding: 0,
                resource: input.source.compute_binding(),
            },
            BindingWrite {
                binding: 1,
                resource: uniform_binding,
            },
            BindingWrite {
                binding: 2,
                resource: levels_target_binding,
            },
            BindingWrite {
                binding: 3,
                resource: shading_binding,
            },
        ];
        if input.awb_mode == FrontPassAwbMode::Compute {
            writes.push(BindingWrite {
                binding: 4,
                resource: awb_buffer_binding,
            });
        }
        self.pipelines
            .select_mut(input.source, input.awb_mode, awb_layout)
            .bind(slot, &writes)?;

        // --- Фаза 3: запись команд GPU ---
        self.timestamps.record_reset(command_buffer, slot)?;
        if input.awb_mode == FrontPassAwbMode::Compute {
            self.awb_buffers.slot(slot)?.record_clear_for_compute(command_buffer)?;
        }
        record_compute_pass_dependency(&self.context, command_buffer);
        self.timestamps
            .record_point(command_buffer, slot, POINT_START, TimestampStage::AllCommandsDone)?;
        self.pipelines
            .select(input.source, input.awb_mode, awb_layout)
            .record_dispatch(command_buffer, slot, &[], groups)?;
        record_compute_pass_dependency(&self.context, command_buffer);

        if let (MosaicStageSlot::Stage(stage), Some(meaning)) = (&mut mosaic_stage, &meaning) {
            let active = self
                .active_plane
                .as_ref()
                .ok_or_else(|| ViewfinderError::InvalidConfig {
                    what: "плоскость переднего прохода отсутствует перед стадией".to_owned(),
                })?;
            if let Some(planes) = active.stage_planes(route)? {
                let stage_frame = MosaicStageFrame {
                    planes,
                    extent: valid_extent,
                    pattern: input.params.pattern,
                    frame_slot: slot,
                    stream: input.stream,
                    sequence: input.sequence,
                    meaning,
                };
                stage.record(command_buffer, &stage_frame).map_err(map_quality_error)?;
                record_compute_pass_dependency(&self.context, command_buffer);
            }
        }
        self.timestamps
            .record_point(command_buffer, slot, POINT_END, TimestampStage::ComputeShaderDone)?;
        if input.awb_mode == FrontPassAwbMode::Compute {
            self.awb_buffers
                .slot(slot)?
                .record_compute_write_to_host_read(command_buffer);
        }

        if let Some(active) = self.active_plane.as_mut() {
            active.last_written = Some(WrittenPlane {
                stream: input.stream,
                sequence: input.sequence,
            });
        }
        self.slots[slot] = FrontSlotState {
            last_record: Some(serial),
            awb_pending: input.awb_mode == FrontPassAwbMode::Compute,
        };
        self.next_serial = RecordSerial(serial.0 + 1);
        Ok(self.current_cleaned_mosaic())
    }

    /// Собирает итоги слота после fence: освобождает выведенные плоскости, сбрасывает наборы дескрипторов и
    /// при наличии забирает статистику AWB.
    pub fn collect(&mut self, frame_slot: usize) -> Result<FrontPassSlotReport, ViewfinderError> {
        let slot = self.check_slot(frame_slot)?;
        let state = self.slots[slot];
        if let Some(completed) = state.last_record {
            self.retired_planes.release_completed(completed);
        }
        self.pipelines.release_slot_after_fence(slot)?;
        let front_gpu_time = self.timestamps.try_collect(slot)?;
        let awb_statistics = if state.awb_pending {
            self.slots[slot].awb_pending = false;
            Some(self.awb_buffers.read(slot)?)
        } else {
            None
        };
        Ok(FrontPassSlotReport {
            front_gpu_time,
            awb_statistics,
        })
    }

    fn awb_layout_for(&self, awb_mode: FrontPassAwbMode, geometry: &CheckedGeometry) -> AwbGroupLayout {
        if awb_mode == FrontPassAwbMode::Skip {
            return AwbGroupLayout::General;
        }
        FrontPassAwbShape {
            valid_cells: (geometry.valid_area.size.width / 2, geometry.valid_area.size.height / 2),
            crop_offset_cells: (
                (geometry.crop.left - geometry.valid_area.left) / 2,
                (geometry.crop.top - geometry.valid_area.top) / 2,
            ),
            crop_cells: (geometry.crop.size.width / 2, geometry.crop.size.height / 2),
            group: (self.local_size.x.get(), self.local_size.y.get()),
            grid: self.config.awb_statistics.grid,
        }
        .group_layout()
    }

    fn check_slot(&self, frame_slot: usize) -> Result<usize, ViewfinderError> {
        if frame_slot < self.slots.len() {
            Ok(frame_slot)
        } else {
            Err(ViewfinderError::FrameSlotOutOfRange {
                slot: frame_slot,
                slots: self.slots.len(),
            })
        }
    }
}

fn check_front_params(params: &IspParams) -> Result<(), ViewfinderError> {
    if params.version != CURRENT_ISP_PARAMS_VERSION {
        return Err(ViewfinderError::ParamsVersionMismatch {
            expected: CURRENT_ISP_PARAMS_VERSION,
            actual: params.version,
        });
    }
    if params.demosaic != DemosaicMethod::Preview {
        return Err(ViewfinderError::UnsupportedParams {
            what: "передний проход видоискателя работает только с демозаиком Preview (2×2)",
        });
    }
    params.output_profile.check_supported()?;
    Ok(())
}

fn map_quality_error(error: QualityError) -> ViewfinderError {
    match error {
        QualityError::Gpu(gpu) => ViewfinderError::Gpu(gpu),
        QualityError::InvalidConfig { what } => ViewfinderError::InvalidConfig { what },
        QualityError::InvalidInput { what } => ViewfinderError::InvalidGeometry { what },
        QualityError::NormalizedPlaneNotWritten => {
            ViewfinderError::NormalizedPlane(crate::normalized_plane::NormalizedPlaneError::NotReady)
        }
        QualityError::LensShadingMap(map) => ViewfinderError::LensShadingMap(map),
        QualityError::UnsupportedOutputProfile(profile) => ViewfinderError::UnsupportedOutputProfile(profile),
        QualityError::LookLut(lut) => ViewfinderError::LookLut(lut),
        QualityError::UnsupportedParams { .. } => ViewfinderError::UnsupportedParams {
            what: "параметры не подходят переднему проходу",
        },
    }
}

#[cfg(test)]
mod tests;
