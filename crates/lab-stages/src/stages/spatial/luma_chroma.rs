//! Пространственный кандидат 2: разномасштабный `LumaChroma` (цветность на четверти разрешения).

use denoise_model::spatial::SpatialVariant;
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::SPATIAL_KNOBS;
use super::{SPATIAL_INPUTS, SpatialLabStage};
use crate::descriptor::{StageDescriptor, StageId};
use crate::registry::StageFactory;

pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("spatial_luma_chroma"),
    title: "Пространственный: Luma/Chroma",
    hint: "Кандидат 2. Чистит крупную цветную сыпь на четверти разрешения и легко сглаживает яркость 3x3 \
           с краестопом по модели шума и карте накопления.",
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
            SpatialVariant::LumaChroma,
        )?))
    },
};
