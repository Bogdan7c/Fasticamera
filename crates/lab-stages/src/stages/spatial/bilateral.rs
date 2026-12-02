//! Пространственный кандидат 3: однопроходный двусторонний фильтр 5x5 в shared-памяти.

use denoise_model::spatial::SpatialVariant;
use isp_vulkan::quality::MosaicStageAccess;

use super::common_knobs::SPATIAL_KNOBS;
use super::{SPATIAL_INPUTS, SpatialLabStage};
use crate::descriptor::{StageDescriptor, StageId};
use crate::registry::StageFactory;

pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("spatial_bilateral"),
    title: "Пространственный: bilateral 5x5",
    hint: "Кандидат 3. Однопроходный совместный двусторонний фильтр 5x5 в shared-памяти (0 байт промежуточных буферов) \
           с нечётным Анскомбом и защитой краёв.",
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
            SpatialVariant::Bilateral,
        )?))
    },
};
