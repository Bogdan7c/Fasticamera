//! Выбор демозаика проявления снимка (DN83): однопроходный `Hamilton–Adams 5×5` или эталонный 8-проходный `Menon 2007`.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, LocalSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use serde::{Deserialize, Serialize};

use super::error::PhotoError;
use super::slicing::DEMOSAIC_HALO;
use super::timing::{PhotoGpuPoint, PhotoGpuTimer};
use crate::quality::demosaic::{MenonPass, create_pass_pipelines};
use crate::quality::pass::{PassPushConstants, QualityPass};
use crate::quality::planes::QualityPlanes;
use crate::shaders::blobs;

/// Единственный слот наборов дескрипторов проявителя.
const SLOT: usize = 0;

/// Привязки однопроходного `v4_demosaic_hamilton_adams.comp`: мозаика (чтение) и три раздельные плоскости R/G/B.
const HAMILTON_ADAMS_BINDINGS: [BindingKind; 4] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadWriteStorageBuffer,
    BindingKind::ReadWriteStorageBuffer,
    BindingKind::ReadWriteStorageBuffer,
];

/// Алгоритм демозаика для проявления снимка (DN83).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoDemosaic {
    /// Однопроходный направленный демозаик `Hamilton–Adams 5×5` (основной путь снимка после DN8/DN83).
    #[default]
    HamiltonAdams5x5,
    /// Восьмипроходный `Menon 2007` с уточнением: замороженный эталон для паритетных тестов и сравнений.
    MenonReference,
}

impl PhotoDemosaic {
    /// Необходимый чётный ореол полосы (пиксели): гарантирует попиксельное совпадение нарезки полос с целым кадром.
    pub const fn halo(self) -> u32 {
        match self {
            // Окно 5×5 читает соседей на ±2; берём чётный запас 4, чтобы граница всегда была внутри ячейки CFA 2×2.
            Self::HamiltonAdams5x5 => 4,
            Self::MenonReference => DEMOSAIC_HALO,
        }
    }

    /// Наибольшее число строк области полосы при `slice_rows`: полоса + ореол с двух сторон + по строке выравнивания.
    pub const fn max_region_rows(self, slice_rows: u32) -> u32 {
        slice_rows + 2 * self.halo() + 2
    }
}

/// Пайплайны выбранного алгоритма демозаика поверх [`QualityPlanes`].
pub(crate) enum PhotoDemosaicPipelines {
    HamiltonAdams(Box<QualityPass>),
    Menon(Vec<(MenonPass, QualityPass)>),
}

impl PhotoDemosaicPipelines {
    pub(crate) fn allocate_planes(
        context: &GpuContext,
        demosaic: PhotoDemosaic,
        extent: vk::Extent2D,
    ) -> Result<QualityPlanes, PhotoError> {
        let planes = match demosaic {
            PhotoDemosaic::HamiltonAdams5x5 => QualityPlanes::new_single_pass_separate(context, extent)?,
            PhotoDemosaic::MenonReference => QualityPlanes::new(context, extent)?,
        };
        Ok(planes)
    }

    pub(crate) fn new(
        context: &GpuContext,
        demosaic: PhotoDemosaic,
        planes: &QualityPlanes,
        local: LocalSize,
    ) -> Result<Self, PhotoError> {
        match demosaic {
            PhotoDemosaic::HamiltonAdams5x5 => {
                let mut pass = QualityPass::new(
                    context,
                    "isp-photo-hamilton-adams",
                    blobs::V4_DEMOSAIC_HAMILTON_ADAMS_COMP,
                    &HAMILTON_ADAMS_BINDINGS,
                    local,
                    1,
                )?;
                let rgb = planes.linear_rgb()?;
                pass.bind_all_slots(&[
                    BindingWrite {
                        binding: 0,
                        resource: planes.mosaic().read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: rgb.red.read_write_binding(),
                    },
                    BindingWrite {
                        binding: 2,
                        resource: rgb.green.read_write_binding(),
                    },
                    BindingWrite {
                        binding: 3,
                        resource: rgb.blue.read_write_binding(),
                    },
                ])?;
                Ok(Self::HamiltonAdams(Box::new(pass)))
            }
            PhotoDemosaic::MenonReference => {
                let menon = create_pass_pipelines(context, planes, local, 1)?;
                Ok(Self::Menon(menon))
            }
        }
    }

    pub(crate) fn check(&self, push: &PassPushConstants) -> Result<(), PhotoError> {
        match self {
            Self::HamiltonAdams(pass) => pass.check(SLOT, push)?,
            Self::Menon(passes) => {
                for (_, pass) in passes {
                    pass.check(SLOT, push)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn record(
        &self,
        context: &GpuContext,
        command_buffer: vk::CommandBuffer,
        push: &PassPushConstants,
        record_timestamps: bool,
        timer: &mut Option<PhotoGpuTimer>,
    ) -> Result<(), PhotoError> {
        match self {
            Self::HamiltonAdams(pass) => {
                record_compute_pass_dependency(context, command_buffer);
                pass.record(command_buffer, SLOT, push)?;
                if record_timestamps {
                    PhotoGpuTimer::mark_if_enabled(timer, command_buffer, PhotoGpuPoint::HamiltonAdams)?;
                }
            }
            Self::Menon(passes) => {
                for (menon_pass, pass) in passes {
                    record_compute_pass_dependency(context, command_buffer);
                    pass.record(command_buffer, SLOT, push)?;
                    if record_timestamps {
                        PhotoGpuTimer::mark_if_enabled(timer, command_buffer, PhotoGpuPoint::Demosaic(*menon_pass))?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn release_slot_after_fence(&self) -> Result<(), PhotoError> {
        match self {
            Self::HamiltonAdams(pass) => pass.release_slot_after_fence(SLOT)?,
            Self::Menon(passes) => {
                for (_, pass) in passes {
                    pass.release_slot_after_fence(SLOT)?;
                }
            }
        }
        Ok(())
    }
}
