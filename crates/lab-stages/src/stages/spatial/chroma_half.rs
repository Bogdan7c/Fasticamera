//! Пространственный вариант `ChromaOnlyHalfRes` (сессия 07 / бэклог #33 + Smart Chroma 10b):
//! двусторонний фильтр 5×5 по цветности `(Cr, Cb)` в полуразрешении (плюс очистка свежих
//! яркостных отсчётов при `luma_strength > 0` и `n_eff < 3`).

use denoise_model::spatial::SpatialVariant;
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::SPATIAL_KNOBS;
use super::{SPATIAL_INPUTS, SpatialLabStage};
use crate::descriptor::{StageDescriptor, StageId};
use crate::registry::StageFactory;

pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("spatial_chroma_half"),
    title: "Пространственный: цветность 1/2",
    hint: "Двусторонний фильтр 5x5 по цветности (Cr, Cb) в полуразрешении (0 байт промежуточных буферов). \
           На накопленном фоне (n_eff >= 3) и при силе яркости = 0 зелёный канал не изменяется бит в бит.",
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
