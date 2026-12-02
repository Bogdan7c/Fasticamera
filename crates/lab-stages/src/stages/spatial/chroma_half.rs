//! Пространственный вариант `ChromaOnlyHalfRes` (сессия 07 / бэклог #33):
//! двусторонний фильтр 5×5 ТОЛЬКО по цветности `(Cr, Cb)` в полуразрешении (зелёный канал нетронут).

use denoise_model::spatial::SpatialVariant;
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::SPATIAL_KNOBS;
use super::{SPATIAL_INPUTS, SpatialLabStage};
use crate::descriptor::{StageDescriptor, StageId};
use crate::registry::StageFactory;

pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("spatial_chroma_half"),
    title: "Пространственный: цветность 1/2",
    hint: "Двусторонний фильтр 5x5 только по цветности (Cr, Cb) в полуразрешении (0 байт промежуточных буферов). \
           Зелёный канал и яркость не изменяются бит в бит.",
    knobs: SPATIAL_KNOBS,
    inputs: SPATIAL_INPUTS,
    access: MosaicStageAccess::ReadNeighbours,
};

pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create: |setup| {
        Ok(Box::new(SpatialLabStage::new(
            setup,
            &STAGE,
            SpatialVariant::ChromaOnlyHalfRes,
        )?))
    },
};
