//! Продуктовый передний проход видоискателя ([`ViewfinderFrontPass`], сессия 08).
//!
//! # Зачем
//! Делит прежний слитый проход видоискателя на уровне границы:
//! `RAW10/RAW16` → [`ViewfinderFrontPass`] (нормированная плоскость `f32` или ячейковое изображение `RGBA16F`
//! со знаковыми значениями ниже чёрного, `SignedBelowBlack`, DN87 + статистика AWB/AE по кадрированию) →
//! [шов `MosaicStage` для шумодава] → [`super::ViewfinderIsp::record_from_cleaned_mosaic`].
//!
//! # Постоянные пайплайны и смена камеры
//! Все 6 пайплайнов (`RAW10`/`RAW16` × без AWB / AWB `SingleTile` / AWB `General`) создаются ОДИН раз в
//! [`ViewfinderFrontPass::new`]: ни смена объектива (`valid_area`), ни зум (раскладка AWB), ни чередование
//! статистики AWB не вызывают компиляций посреди сессии. Буфер очищенной мозаики выделяется лениво под размер
//! полезной области; при смене объектива прежний буфер уходит в отложенное уничтожение после fence слота
//! (`collect`), без ожиданий GPU.

pub mod awb_layout;
mod levels_summary;
mod output_storage;
pub mod summary;
pub mod summary_pipelines;
mod uniforms;

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::{BindingWrite, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use isp_model::demosaic::DemosaicMethod;
use isp_model::params::{CURRENT_ISP_PARAMS_VERSION, IspParams};
use isp_model::statistics::{AwbStatistics, AwbStatisticsSettings};

pub use self::awb_layout::FrontPassAwbShape;
use self::levels_summary::FrontPassLevelsSummary;
pub use self::output_storage::FrontPassOutputStorage;
use self::output_storage::{AllocatedFrontOutput, FrontPassPipelines};
use self::summary::FrontSummary;
use self::summary_pipelines::FrontLevelsPassVariant;
use self::uniforms::pack_front_uniforms;
pub use self::uniforms::{
    CheckedFrontGeometry, FRONT_PASS_UNIFORM_BYTES, FrontPreviewPacking, pack_front_uniforms_raw,
    pack_front_uniforms_raw_with_preview,
};
use super::awb_group_layout::AwbGroupLayout;
use super::config::{LargestMosaicConfig, MAX_FRAME_SLOTS, WorkgroupSizeConfig};
use super::error::ViewfinderError;
use super::geometry::{CheckedGeometry, ViewfinderGeometry, check_geometry};
use super::preview_grid::{PreviewGridPlan, PreviewSamplingMode};
use super::retirement::{RecordSerial, RetirementQueue};
pub use super::statistics::AwbTileBuffers;
use crate::lens_shading_map::{LensShadingMapBuffer, LensShadingMapLimits};
use crate::normalized_plane::CleanedMosaic;
use crate::plane_mapping::PlaneMapping;
use crate::plane_meaning::{PlaneMeaningFacts, PlaneMeaningSlots};
use crate::quality::input::source_addressing;
use crate::quality::mosaic_stage::{LevelsTarget, MosaicStageFrame, MosaicStageSlot, StageRoute};
use crate::quality::{NeighbourStagePlanes, QualityError, StreamGeneration};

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
    /// Формат выхода очищенной мозаики (`FloatPlane` для внешних `f32`-стадий или `CellImageDn`).
    pub output_storage: FrontPassOutputStorage,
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
            output_storage: FrontPassOutputStorage::FloatPlane,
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
        if self.output_storage == FrontPassOutputStorage::CellImageDn
            && self.neighbour_stage_planes == NeighbourStagePlanes::Reserved
        {
            return invalid("CellImageDn не поддерживает запасные плоскости ReadNeighbours".to_owned());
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

/// Продуктовый передний проход видоискателя (уровни + виньетирование + баланс белого + опционально AWB и стадия).
pub struct ViewfinderFrontPass {
    pipelines: FrontPassPipelines,
    active_output: Option<AllocatedFrontOutput>,
    retired_outputs: RetirementQueue<AllocatedFrontOutput>,
    uniform_buffers: Vec<HostBuffer>,
    lens_shading_maps: Vec<LensShadingMapBuffer>,
    plane_meaning: PlaneMeaningSlots,
    awb_buffers: AwbTileBuffers,
    /// Близнецы со сводкой уровней и её буферы; `None`, пока слой сводки не взведён (`ensure_levels_summary`).
    levels_summary: Option<FrontPassLevelsSummary>,
    timestamps: GpuTimestamps,
    slots: Vec<FrontSlotState>,
    next_serial: RecordSerial,
    config: ViewfinderFrontPassConfig,
    local_size: LocalSize,
    context: GpuContext,
}

impl ViewfinderFrontPass {
    /// Создаёт передний проход: проверяет конфиг и компилирует постоянные пайплайны.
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
            pipelines: FrontPassPipelines::new(context, local_size, slots, config.output_storage)?,
            active_output: None,
            retired_outputs: RetirementQueue::default(),
            uniform_buffers,
            lens_shading_maps,
            plane_meaning: PlaneMeaningSlots::new(context, slots).map_err(map_quality_error)?,
            awb_buffers: AwbTileBuffers::new(context, slots, config.awb_statistics.grid)?,
            levels_summary: None,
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
        match self.active_output.as_ref() {
            Some(active) => active.cleaned_mosaic(),
            None => CleanedMosaic::Absent,
        }
    }

    /// Память GPU активного выхода переднего прохода (с запасными плоскостями стадии, если они зарезервированы).
    pub fn plane_memory_bytes(&self) -> u64 {
        self.active_output.as_ref().map_or(0, AllocatedFrontOutput::total_bytes)
    }

    /// Сколько старых выходов (после смены объектива) ждут завершения GPU.
    pub fn retired_planes_count(&self) -> usize {
        self.retired_outputs.len()
    }

    /// Сбрасывает готовность очищенной мозаики при уходе потока (смена камеры / остановка потока):
    /// протухший буфер не может быть прочитан следующим потоком.
    pub fn invalidate_plane(&mut self) {
        if let Some(active) = self.active_output.as_mut() {
            active.invalidate();
        }
    }

    /// Сигнал «записанный в `frame_slot` кадр НЕ был отправлен на GPU» (бэклог № 27):
    /// снимает ожидание AWB слота и помечает выход неготовностью.
    pub fn note_frame_not_submitted(&mut self, frame_slot: usize) {
        if let Some(slot) = self.slots.get_mut(frame_slot) {
            slot.awb_pending = false;
        }
        self.discard_levels_summary_pending(frame_slot);
        if let Some(active) = self.active_output.as_mut() {
            active.reset_after_not_submitted();
        }
    }

    /// Записывает передний проход (и опциональную стадию шумодава) без промежуточных ожиданий GPU.
    /// Все проверки выполняются до мутации слота и записи команд.
    pub fn record_with_mosaic_stage(
        &mut self,
        command_buffer: vk::CommandBuffer,
        input: &ViewfinderFrontFrame<'_>,
        mosaic_stage: MosaicStageSlot<'_>,
    ) -> Result<CleanedMosaic<'_>, ViewfinderError> {
        self.record_inner(command_buffer, input, mosaic_stage, None, FrontSummary::Off)
    }

    /// Записывает передний проход в сетке превью [`PreviewGridPlan`] (`AreaBox` под экран или `Native1x1` при зуме)
    /// в ячейковое хранилище `CellImageDn` без перевыделения буферов при изменении зума.
    pub fn record_preview_grid(
        &mut self,
        command_buffer: vk::CommandBuffer,
        input: &ViewfinderFrontFrame<'_>,
        preview_grid: &PreviewGridPlan,
    ) -> Result<CleanedMosaic<'_>, ViewfinderError> {
        self.record_preview_grid_with_summary(command_buffer, input, preview_grid, FrontSummary::Off)
    }

    fn record_inner(
        &mut self,
        command_buffer: vk::CommandBuffer,
        input: &ViewfinderFrontFrame<'_>,
        mut mosaic_stage: MosaicStageSlot<'_>,
        preview_grid: Option<&PreviewGridPlan>,
        summary: FrontSummary,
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

        let (
            sampling,
            dispatch_cells,
            active_extent,
            capacity_extent,
            origin_in_valid,
            lens_shading_size,
            preview_packing,
            awb_extent,
            effective_geometry,
        ) = match preview_grid {
            None => {
                let cells = (valid_extent.width / 2, valid_extent.height / 2);
                (
                    PreviewSamplingMode::Native1x1,
                    cells,
                    valid_extent,
                    valid_extent,
                    vk::Offset2D { x: 0, y: 0 },
                    valid_area_rect.size,
                    None,
                    checked_geometry.crop.size,
                    checked_geometry,
                )
            }
            Some(plan) => {
                if !plan.fits_within_crop(checked_geometry.crop) {
                    return Err(ViewfinderError::InvalidGeometry {
                        what: format!(
                            "кадрирование плана превью {:?} не укладывается в геометрию кадра {:?}",
                            plan.source_crop, checked_geometry.crop
                        ),
                    });
                }
                let active_extent = vk::Extent2D {
                    width: plan.output_cells.width * 2,
                    height: plan.output_cells.height * 2,
                };
                let capacity_extent = vk::Extent2D {
                    width: plan.capacity_cells.width * 2,
                    height: plan.capacity_cells.height * 2,
                };
                let packing = FrontPreviewPacking::from_plan(plan, valid_area_rect);
                let awb_extent = if packing.offset_cells == (0, 0) && plan.sampling == PreviewSamplingMode::Native1x1 {
                    checked_geometry.crop.size
                } else {
                    PixelSize::new(active_extent.width, active_extent.height)
                };
                let mut effective = checked_geometry;
                effective.crop = plan.source_crop;
                (
                    plan.sampling,
                    (plan.output_cells.width, plan.output_cells.height),
                    active_extent,
                    capacity_extent,
                    plan.cell_image_origin_in_valid,
                    plan.isp_geometry.valid_area.size,
                    Some(packing),
                    awb_extent,
                    effective,
                )
            }
        };

        if input.awb_mode == FrontPassAwbMode::Compute {
            self.config.awb_statistics.check_for_mosaic(awb_extent)?;
        }
        let route = StageRoute::for_slot(&mosaic_stage);
        if self.config.output_storage == FrontPassOutputStorage::CellImageDn && route != StageRoute::NoStage {
            return Err(ViewfinderError::InvalidConfig {
                what: "внешняя стадия MosaicStage требует FloatPlane, а передний проход настроен на CellImageDn"
                    .to_owned(),
            });
        }
        if route.levels_target() == LevelsTarget::NeighbourStageInput
            && self.config.neighbour_stage_planes == NeighbourStagePlanes::NotReserved
        {
            return Err(ViewfinderError::InvalidConfig {
                what: "стадия «чтение соседей» требует NeighbourStagePlanes::Reserved".to_owned(),
            });
        }
        self.lens_shading_maps[slot].check(&input.params.lens_shading, lens_shading_size)?;

        let awb_layout = self.awb_layout_for(input.awb_mode, &effective_geometry, preview_grid, preview_packing);
        let groups = WorkgroupCount::covering(dispatch_cells.0, dispatch_cells.1, self.local_size);
        let summary_plan = self.plan_levels_summary(summary, dispatch_cells, sampling)?;
        let variant = FrontLevelsPassVariant::new(input.source, input.awb_mode, awb_layout, sampling);
        self.pass_pipeline(&summary_plan, variant)?
            .check_dispatch_shape(0, groups)?;

        // Ленивое выделение / пересоздание выхода (ёмкость меняется только при смене потока или соотношения сторон).
        let needs_new_output = self
            .active_output
            .as_ref()
            .is_none_or(|p| p.capacity_extent() != capacity_extent);
        let mut candidate_output = if needs_new_output {
            Some(AllocatedFrontOutput::new(
                &self.context,
                capacity_extent,
                self.config.output_storage,
                self.config.neighbour_stage_planes,
            )?)
        } else {
            None
        };
        let target_output_ref = candidate_output
            .as_ref()
            .or(self.active_output.as_ref())
            .ok_or_else(|| ViewfinderError::InvalidConfig {
                what: "внутренняя ошибка: выход переднего прохода не подготовлен".to_owned(),
            })?;

        let shading_binding_preview = self.lens_shading_maps[slot].binding();
        let meaning = match &mosaic_stage {
            MosaicStageSlot::Empty => None,
            MosaicStageSlot::Stage(_) => Some(
                self.plane_meaning
                    .preview(
                        slot,
                        PlaneMeaningFacts::for_viewfinder_front_pass(input.params, active_extent),
                        shading_binding_preview,
                    )
                    .map_err(map_quality_error)?,
            ),
        };
        if let (MosaicStageSlot::Stage(stage), Some(meaning)) = (&mosaic_stage, &meaning)
            && let Some(planes) = target_output_ref.stage_planes(route)?
        {
            let stage_frame = MosaicStageFrame {
                planes,
                extent: active_extent,
                pattern: input.params.pattern,
                frame_slot: slot,
                stream: input.stream,
                sequence: input.sequence,
                meaning,
            };
            stage.check(&stage_frame).map_err(map_quality_error)?;
        }

        // --- Фаза 2: проверки пройдены — закрепляем выход, пишем буферы и привязки ---
        let serial = self.next_serial;
        if let Some(new_output) = candidate_output.take()
            && let Some(old_output) = self.active_output.replace(new_output)
        {
            self.retired_outputs.retire(old_output, serial);
        }
        let uniform_bytes = pack_front_uniforms(
            input.params,
            &effective_geometry,
            addressing.row_stride_bytes,
            &self.config.awb_statistics,
            preview_packing,
        );
        self.uniform_buffers[slot].write_bytes(0, &uniform_bytes)?;
        self.lens_shading_maps[slot].prepare(&input.params.lens_shading, lens_shading_size)?;
        let shading_binding = self.lens_shading_maps[slot].binding();
        if let Some(meaning) = &meaning {
            self.plane_meaning
                .write_prepared(slot, meaning)
                .map_err(map_quality_error)?;
        }

        let awb_buffer_binding = self.awb_buffers.slot(slot)?.binding();
        let uniform_binding = self.uniform_buffers[slot].binding();
        let levels_target_binding = self
            .active_output
            .as_ref()
            .ok_or_else(|| ViewfinderError::InvalidConfig {
                what: "выход переднего прохода отсутствует".to_owned(),
            })?
            .levels_target_binding(route)?;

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
        self.push_levels_summary_binding(&summary_plan, variant, slot, &mut writes)?;
        self.pass_pipeline_mut(&summary_plan, variant)?.bind(slot, &writes)?;

        // --- Фаза 3: запись команд GPU ---
        self.timestamps.record_reset(command_buffer, slot)?;
        if input.awb_mode == FrontPassAwbMode::Compute {
            self.awb_buffers.slot(slot)?.record_clear_for_compute(command_buffer)?;
        }
        record_compute_pass_dependency(&self.context, command_buffer);
        if let Some(active) = self.active_output.as_ref() {
            active.record_prepare_write(command_buffer);
        }
        self.timestamps
            .record_point(command_buffer, slot, POINT_START, TimestampStage::AllCommandsDone)?;
        self.record_pass_dispatch(command_buffer, slot, &summary_plan, variant, groups)?;
        record_compute_pass_dependency(&self.context, command_buffer);

        if let (MosaicStageSlot::Stage(stage), Some(meaning)) = (&mut mosaic_stage, &meaning) {
            let active = self
                .active_output
                .as_ref()
                .ok_or_else(|| ViewfinderError::InvalidConfig {
                    what: "выход переднего прохода отсутствует перед стадией".to_owned(),
                })?;
            if let Some(planes) = active.stage_planes(route)? {
                let stage_frame = MosaicStageFrame {
                    planes,
                    extent: active_extent,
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
        if let Some(active) = self.active_output.as_mut() {
            active.record_finish_write(command_buffer);
        }
        self.timestamps
            .record_point(command_buffer, slot, POINT_END, TimestampStage::ComputeShaderDone)?;
        if input.awb_mode == FrontPassAwbMode::Compute {
            self.awb_buffers
                .slot(slot)?
                .record_compute_write_to_host_read(command_buffer);
        }

        if let Some(active) = self.active_output.as_mut() {
            // Как плоскость лежит на сенсоре: у уменьшенной сетки (`AreaBox`) хвост читает по точным началу и шагу.
            let plane_mapping = preview_grid.map_or(PlaneMapping::Native, |plan| plan.plane_mapping(valid_area_rect));
            active.mark_written(
                active_extent,
                origin_in_valid,
                plane_mapping,
                input.stream,
                input.sequence,
            );
        }
        self.slots[slot] = FrontSlotState {
            last_record: Some(serial),
            awb_pending: input.awb_mode == FrontPassAwbMode::Compute,
        };
        self.next_serial = RecordSerial(serial.0 + 1);
        Ok(self.current_cleaned_mosaic())
    }

    /// Собирает итоги слота после fence: освобождает выведенные выходы, сбрасывает наборы дескрипторов и
    /// при наличии забирает статистику AWB.
    pub fn collect(&mut self, frame_slot: usize) -> Result<FrontPassSlotReport, ViewfinderError> {
        let slot = self.check_slot(frame_slot)?;
        let state = self.slots[slot];
        if let Some(completed) = state.last_record {
            self.retired_outputs.release_completed(completed);
        }
        self.pipelines.release_slot_after_fence(slot)?;
        self.release_levels_summary_slot_after_fence(slot)?;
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

    fn awb_layout_for(
        &self,
        awb_mode: FrontPassAwbMode,
        geometry: &CheckedGeometry,
        preview_grid: Option<&PreviewGridPlan>,
        preview_packing: Option<FrontPreviewPacking>,
    ) -> AwbGroupLayout {
        if awb_mode == FrontPassAwbMode::Skip {
            return AwbGroupLayout::General;
        }
        match (preview_grid, preview_packing) {
            (Some(plan), Some(packing))
                if !(packing.offset_cells == (0, 0) && plan.sampling == PreviewSamplingMode::Native1x1) =>
            {
                let cells = (plan.output_cells.width, plan.output_cells.height);
                FrontPassAwbShape {
                    valid_cells: cells,
                    crop_offset_cells: (0, 0),
                    crop_cells: cells,
                    group: (self.local_size.x.get(), self.local_size.y.get()),
                    grid: self.config.awb_statistics.grid,
                }
                .group_layout()
            }
            _ => FrontPassAwbShape {
                valid_cells: (geometry.valid_area.size.width / 2, geometry.valid_area.size.height / 2),
                crop_offset_cells: (
                    (geometry.crop.left - geometry.valid_area.left) / 2,
                    (geometry.crop.top - geometry.valid_area.top) / 2,
                ),
                crop_cells: (geometry.crop.size.width / 2, geometry.crop.size.height / 2),
                group: (self.local_size.x.get(), self.local_size.y.get()),
                grid: self.config.awb_statistics.grid,
            }
            .group_layout(),
        }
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

/// Проверяет параметры переднего прохода / слитого RAW-шумодава.
pub fn check_front_params(params: &IspParams) -> Result<(), ViewfinderError> {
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

/// Проверяет геометрию RAW-источника для переднего прохода / слитого RAW-шумодава.
pub fn check_front_raw_geometry(
    geometry: &ViewfinderGeometry,
    source: &MosaicSource,
) -> Result<CheckedFrontGeometry, ViewfinderError> {
    let checked = check_geometry(geometry, source)?;
    let valid_area = ValidArea {
        left: geometry.valid_area.left,
        top: geometry.valid_area.top,
        width: geometry.valid_area.size.width,
        height: geometry.valid_area.size.height,
    };
    let valid_extent = vk::Extent2D {
        width: valid_area.width,
        height: valid_area.height,
    };
    let addressing = source_addressing(source, valid_area, valid_extent).map_err(map_quality_error)?;
    Ok(CheckedFrontGeometry {
        valid_area: checked.valid_area,
        crop: checked.crop,
        raw10_row_stride_bytes: addressing.row_stride_bytes,
        valid_extent,
    })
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
