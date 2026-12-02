//! Пространственный кандидат 1: 3-уровневый стационарный вейвлет (`à trous`).

use denoise_model::spatial::SpatialVariant;
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::SPATIAL_KNOBS;
use super::{SPATIAL_INPUTS, SpatialLabStage};
use crate::descriptor::{StageDescriptor, StageId};
use crate::registry::StageFactory;

pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("spatial_wavelet"),
    title: "Пространственный: вейвлет a trous",
    hint: "Кандидат 1. Многомасштабная чистка на 3 масштабах (шаги 1, 2, 4 ячеек) в пространстве (Y, Cr, Cb, Dg) \
           с векторным сжатием цветного шума и учётом карты накопления.",
    knobs: SPATIAL_KNOBS,
    inputs: SPATIAL_INPUTS,
    access: MosaicStageAccess::ReadNeighbours,
};

pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create: |setup| Ok(Box::new(SpatialLabStage::new(setup, &STAGE, SpatialVariant::Wavelet)?)),
};
