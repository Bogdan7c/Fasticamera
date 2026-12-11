//! Хранилище выхода и пайплайны продуктового переднего прохода видоискателя.
//!
//! Поддерживает два формата результата:
//! - [`FrontPassOutputStorage::FloatPlane`]: поотсчётная плоскость `f32` (совместима с внешними стадиями `MosaicStage`);
//! - [`FrontPassOutputStorage::CellImageDn`]: ячейковое изображение `RGBA16F` (`DN 0..1024`, один тексел = ячейка CFA 2×2),
//!   втрое экономящее память и полосу DDR без отдельной `f32`-стадии.

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, ComputePipeline, ComputePipelineDesc, DescriptorResource, LocalSize, SpecializationConstant,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};

use super::AWB_LAYOUT_CONSTANT_ID;
use super::FrontPassAwbMode;
use crate::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicFrame, NormalizedMosaicPlane};
use crate::plane_mapping::PlaneMapping;
use crate::quality::mosaic_stage::{LevelsTarget, MosaicStageAccess, MosaicStagePlanes, NeighbourPlanes, StageRoute};
use crate::quality::{NeighbourStagePlanes, StreamGeneration};
use crate::shaders::blobs;
use crate::viewfinder::awb_group_layout::AwbGroupLayout;
use crate::viewfinder::error::ViewfinderError;
use crate::viewfinder::preview_grid::PreviewSamplingMode;

/// Куда продуктовый передний проход записывает очищенную мозаику кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrontPassOutputStorage {
    /// Линейная поотсчётная плоскость `f32` (`NormalizedMosaicPlane`).
    #[default]
    FloatPlane,
    /// Ячейковое изображение `RGBA16F` (`CleanedCellImage`, безразмерный DN `0..1024`).
    CellImageDn,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WrittenPlane {
    pub stream: StreamGeneration,
    pub sequence: u64,
    pub active_extent: vk::Extent2D,
    pub origin_in_valid_area: vk::Offset2D,
    pub plane_mapping: PlaneMapping,
}

struct ReservedNeighbourBuffers {
    input: DeviceBuffer,
    scratch: DeviceBuffer,
}

enum OutputBacking {
    FloatPlane {
        plane: DeviceBuffer,
        neighbour_planes: Option<ReservedNeighbourBuffers>,
    },
    CellImageDn {
        image: StorageImage,
        previous_use: StorageImagePreviousUse,
    },
}

/// Выделенный буфер или `StorageImage` очищенной мозаики с ёмкостью `capacity_extent`.
pub(super) struct AllocatedFrontOutput {
    capacity_extent: vk::Extent2D,
    last_written: Option<WrittenPlane>,
    backing: OutputBacking,
}

impl AllocatedFrontOutput {
    pub fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        output_storage: FrontPassOutputStorage,
        neighbour_policy: NeighbourStagePlanes,
    ) -> Result<Self, ViewfinderError> {
        let backing = match output_storage {
            FrontPassOutputStorage::FloatPlane => {
                let bytes = NormalizedMosaicPlane::bytes_for(extent);
                let plane = DeviceBuffer::new(context, bytes)?;
                let neighbour_planes = match neighbour_policy {
                    NeighbourStagePlanes::NotReserved => None,
                    NeighbourStagePlanes::Reserved => Some(ReservedNeighbourBuffers {
                        input: DeviceBuffer::new(context, bytes)?,
                        scratch: DeviceBuffer::new(context, bytes)?,
                    }),
                };
                OutputBacking::FloatPlane {
                    plane,
                    neighbour_planes,
                }
            }
            FrontPassOutputStorage::CellImageDn => {
                let cell_extent = CleanedCellImage::cell_extent(extent);
                let image = StorageImage::new(
                    context,
                    &StorageImageDesc {
                        extent: cell_extent,
                        format_policy: StorageFormatPolicy::HalfFloatOnly,
                        usage: StorageImageUsage::ComputeWriteSampledRead,
                    },
                )?;
                OutputBacking::CellImageDn {
                    image,
                    previous_use: StorageImagePreviousUse::NotUsedYet,
                }
            }
        };
        Ok(Self {
            capacity_extent: extent,
            last_written: None,
            backing,
        })
    }

    pub fn capacity_extent(&self) -> vk::Extent2D {
        self.capacity_extent
    }

    pub fn total_bytes(&self) -> u64 {
        match &self.backing {
            OutputBacking::FloatPlane {
                plane,
                neighbour_planes,
            } => {
                let neighbour_bytes = neighbour_planes
                    .as_ref()
                    .map_or(0, |n| n.input.size_bytes() + n.scratch.size_bytes());
                plane.size_bytes() + neighbour_bytes
            }
            OutputBacking::CellImageDn { image, .. } => image.size_bytes(),
        }
    }

    pub fn stage_planes(&self, route: StageRoute) -> Result<Option<MosaicStagePlanes<'_>>, ViewfinderError> {
        match (&self.backing, route) {
            (_, StageRoute::NoStage) => Ok(None),
            (OutputBacking::FloatPlane { plane, .. }, StageRoute::Stage(MosaicStageAccess::InPlace)) => {
                Ok(Some(MosaicStagePlanes::InPlace { mosaic: plane }))
            }
            (
                OutputBacking::FloatPlane {
                    plane,
                    neighbour_planes,
                },
                StageRoute::Stage(MosaicStageAccess::ReadNeighbours),
            ) => {
                let reserved = neighbour_planes
                    .as_ref()
                    .ok_or_else(|| ViewfinderError::InvalidConfig {
                        what: "стадия «чтение соседей» без выделенных запасных плоскостей".to_owned(),
                    })?;
                Ok(Some(MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                    input: &reserved.input,
                    scratch: &reserved.scratch,
                    output: plane,
                })))
            }
            (OutputBacking::CellImageDn { .. }, StageRoute::Stage(_)) => Err(ViewfinderError::InvalidConfig {
                what: "внешняя стадия MosaicStage не работает поверх ячейкового RGBA16F".to_owned(),
            }),
        }
    }

    pub fn levels_target_binding(&self, route: StageRoute) -> Result<DescriptorResource, ViewfinderError> {
        match (&self.backing, route.levels_target()) {
            (OutputBacking::FloatPlane { plane, .. }, LevelsTarget::FinalPlane) => Ok(plane.read_write_binding()),
            (OutputBacking::FloatPlane { neighbour_planes, .. }, LevelsTarget::NeighbourStageInput) => {
                Ok(neighbour_planes
                    .as_ref()
                    .ok_or_else(|| ViewfinderError::InvalidConfig {
                        what: "запасные плоскости стадии не выделены".to_owned(),
                    })?
                    .input
                    .read_write_binding())
            }
            (OutputBacking::CellImageDn { image, .. }, LevelsTarget::FinalPlane) => Ok(image.storage_binding()),
            (OutputBacking::CellImageDn { .. }, LevelsTarget::NeighbourStageInput) => {
                Err(ViewfinderError::InvalidConfig {
                    what: "внешняя стадия чтения соседей несовместима с ячейковым RGBA16F".to_owned(),
                })
            }
        }
    }

    /// Ставит барьер перед записью шейдера (`StorageImage` переводится в `GENERAL` с учётом прошлого использования).
    pub fn record_prepare_write(&self, command_buffer: vk::CommandBuffer) {
        if let OutputBacking::CellImageDn { image, previous_use } = &self.backing {
            image.record_prepare_for_compute_write(command_buffer, *previous_use);
        }
    }

    /// Переводит `CellImageDn` в `SHADER_READ_ONLY_OPTIMAL` для следующего compute-прохода (видоискателя).
    pub fn record_finish_write(&mut self, command_buffer: vk::CommandBuffer) {
        if let OutputBacking::CellImageDn { image, previous_use } = &mut self.backing {
            image.record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
            *previous_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        }
    }

    pub fn invalidate(&mut self) {
        self.last_written = None;
    }

    pub fn reset_after_not_submitted(&mut self) {
        self.last_written = None;
        if let OutputBacking::CellImageDn { previous_use, .. } = &mut self.backing {
            *previous_use = StorageImagePreviousUse::NotUsedYet;
        }
    }

    pub fn mark_written(
        &mut self,
        active_extent: vk::Extent2D,
        origin_in_valid_area: vk::Offset2D,
        plane_mapping: PlaneMapping,
        stream: StreamGeneration,
        sequence: u64,
    ) {
        self.last_written = Some(WrittenPlane {
            stream,
            sequence,
            active_extent,
            origin_in_valid_area,
            plane_mapping,
        });
    }

    pub fn cleaned_mosaic(&self) -> CleanedMosaic<'_> {
        let Some(written) = self.last_written else {
            return CleanedMosaic::NotReady;
        };
        let frame = match &self.backing {
            OutputBacking::FloatPlane { plane, .. } => CleanedMosaicFrame::from_plane(
                NormalizedMosaicPlane::new(plane, written.active_extent),
                written.stream,
                written.sequence,
            ),
            OutputBacking::CellImageDn { image, .. } => CleanedMosaicFrame::from_cell_image(
                CleanedCellImage::with_origin_in_valid_area(image, written.active_extent, written.origin_in_valid_area)
                    .with_plane_mapping(written.plane_mapping),
                written.stream,
                written.sequence,
            ),
        };
        CleanedMosaic::Ready(frame)
    }
}

struct FrontPassPipelineFamily {
    raw10: ComputePipeline,
    raw16: ComputePipeline,
    raw10_awb_single: ComputePipeline,
    raw10_awb_general: ComputePipeline,
    raw16_awb_single: ComputePipeline,
    raw16_awb_general: ComputePipeline,
}

impl FrontPassPipelineFamily {
    #[expect(
        clippy::too_many_arguments,
        reason = "четыре предкомпилированных SPIR-V варианта переднего прохода"
    )]
    fn new(
        context: &GpuContext,
        local: LocalSize,
        frame_slots: usize,
        output_binding: BindingKind,
        prefix: &str,
        spv_r10: &'static [u8],
        spv_r16: &'static [u8],
        spv_r10_awb: &'static [u8],
        spv_r16_awb: &'static [u8],
    ) -> Result<Self, ViewfinderError> {
        let make = |label: &'static str,
                    spirv: &'static [u8],
                    source: BindingKind,
                    awb_layout: Option<AwbGroupLayout>|
         -> Result<ComputePipeline, ViewfinderError> {
            let mut bindings = vec![
                source,
                BindingKind::UniformBuffer,
                output_binding,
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
        let label = |suffix: &'static str| -> &'static str {
            match (prefix, suffix) {
                ("area", "r10") => "isp-vf-front-area-raw10",
                ("area", "r16") => "isp-vf-front-area-raw16",
                ("area", "r10s") => "isp-vf-front-area-raw10-awb-single",
                ("area", "r10g") => "isp-vf-front-area-raw10-awb-general",
                ("area", "r16s") => "isp-vf-front-area-raw16-awb-single",
                ("area", "r16g") => "isp-vf-front-area-raw16-awb-general",
                (_, "r10") => "isp-vf-front-raw10",
                (_, "r16") => "isp-vf-front-raw16",
                (_, "r10s") => "isp-vf-front-raw10-awb-single",
                (_, "r10g") => "isp-vf-front-raw10-awb-general",
                (_, "r16s") => "isp-vf-front-raw16-awb-single",
                _ => "isp-vf-front-raw16-awb-general",
            }
        };
        Ok(Self {
            raw10: make(label("r10"), spv_r10, BindingKind::ReadOnlyStorageBuffer, None)?,
            raw16: make(label("r16"), spv_r16, BindingKind::SampledImage, None)?,
            raw10_awb_single: make(
                label("r10s"),
                spv_r10_awb,
                BindingKind::ReadOnlyStorageBuffer,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw10_awb_general: make(
                label("r10g"),
                spv_r10_awb,
                BindingKind::ReadOnlyStorageBuffer,
                Some(AwbGroupLayout::General),
            )?,
            raw16_awb_single: make(
                label("r16s"),
                spv_r16_awb,
                BindingKind::SampledImage,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw16_awb_general: make(
                label("r16g"),
                spv_r16_awb,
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

    fn release_slot_after_fence(&mut self, slot: usize) -> Result<(), ViewfinderError> {
        self.raw10.release_slot_after_fence(slot)?;
        self.raw16.release_slot_after_fence(slot)?;
        self.raw10_awb_single.release_slot_after_fence(slot)?;
        self.raw10_awb_general.release_slot_after_fence(slot)?;
        self.raw16_awb_single.release_slot_after_fence(slot)?;
        self.raw16_awb_general.release_slot_after_fence(slot)?;
        Ok(())
    }
}

/// Постоянные пайплайны переднего прохода под выбранное хранилище (`1:1`, а для `CellImageDn` также `AreaBox`).
pub(super) struct FrontPassPipelines {
    native: FrontPassPipelineFamily,
    area_box: Option<FrontPassPipelineFamily>,
}

impl FrontPassPipelines {
    pub fn new(
        context: &GpuContext,
        local: LocalSize,
        frame_slots: usize,
        output_storage: FrontPassOutputStorage,
    ) -> Result<Self, ViewfinderError> {
        let output_binding = match output_storage {
            FrontPassOutputStorage::FloatPlane => BindingKind::ReadWriteStorageBuffer,
            FrontPassOutputStorage::CellImageDn => BindingKind::StorageImageWrite,
        };
        let (spv_r10, spv_r16, spv_r10_awb, spv_r16_awb) = match output_storage {
            FrontPassOutputStorage::FloatPlane => (
                blobs::VIEWFINDER_FRONT_RAW10_COMP,
                blobs::VIEWFINDER_FRONT_RAW16_COMP,
                blobs::VIEWFINDER_FRONT_RAW10_AWB_COMP,
                blobs::VIEWFINDER_FRONT_RAW16_AWB_COMP,
            ),
            FrontPassOutputStorage::CellImageDn => (
                blobs::VIEWFINDER_FRONT_CELL_RAW10_COMP,
                blobs::VIEWFINDER_FRONT_CELL_RAW16_COMP,
                blobs::VIEWFINDER_FRONT_CELL_RAW10_AWB_COMP,
                blobs::VIEWFINDER_FRONT_CELL_RAW16_AWB_COMP,
            ),
        };
        let native = FrontPassPipelineFamily::new(
            context,
            local,
            frame_slots,
            output_binding,
            "native",
            spv_r10,
            spv_r16,
            spv_r10_awb,
            spv_r16_awb,
        )?;
        let area_box = match output_storage {
            FrontPassOutputStorage::FloatPlane => None,
            FrontPassOutputStorage::CellImageDn => Some(FrontPassPipelineFamily::new(
                context,
                local,
                frame_slots,
                output_binding,
                "area",
                blobs::VIEWFINDER_FRONT_CELL_AREA_RAW10_COMP,
                blobs::VIEWFINDER_FRONT_CELL_AREA_RAW16_COMP,
                blobs::VIEWFINDER_FRONT_CELL_AREA_RAW10_AWB_COMP,
                blobs::VIEWFINDER_FRONT_CELL_AREA_RAW16_AWB_COMP,
            )?),
        };
        Ok(Self { native, area_box })
    }

    pub fn select(
        &self,
        source: &MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
        sampling: PreviewSamplingMode,
    ) -> Result<&ComputePipeline, ViewfinderError> {
        match sampling {
            PreviewSamplingMode::Native1x1 => Ok(self.native.select(source, awb, layout)),
            PreviewSamplingMode::AreaBox { .. } => {
                let family = self.area_box.as_ref().ok_or_else(|| ViewfinderError::InvalidConfig {
                    what: "area-box превью поддержано только для CellImageDn".to_owned(),
                })?;
                Ok(family.select(source, awb, layout))
            }
        }
    }

    pub fn select_mut(
        &mut self,
        source: &MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
        sampling: PreviewSamplingMode,
    ) -> Result<&mut ComputePipeline, ViewfinderError> {
        match sampling {
            PreviewSamplingMode::Native1x1 => Ok(self.native.select_mut(source, awb, layout)),
            PreviewSamplingMode::AreaBox { .. } => {
                let family = self.area_box.as_mut().ok_or_else(|| ViewfinderError::InvalidConfig {
                    what: "area-box превью поддержано только для CellImageDn".to_owned(),
                })?;
                Ok(family.select_mut(source, awb, layout))
            }
        }
    }

    pub fn release_slot_after_fence(&mut self, slot: usize) -> Result<(), ViewfinderError> {
        self.native.release_slot_after_fence(slot)?;
        if let Some(area) = self.area_box.as_mut() {
            area.release_slot_after_fence(slot)?;
        }
        Ok(())
    }
}
