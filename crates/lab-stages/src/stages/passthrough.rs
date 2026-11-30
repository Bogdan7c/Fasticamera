//! Пустая стадия: не записывает ни одной команды. Нужна, чтобы проверить сам шов: с ней картинка цепочки
//! стенда равна картинке продукта бит-в-бит (стадия есть, а мозаика не тронута).

use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};

use crate::descriptor::{StageDescriptor, StageId};
use crate::registry::{StageCreateError, StageFactory};
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};

/// Описание пустой стадии.
pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("passthrough"),
    title: "Пустая стадия",
    hint: "Ничего не делает. Проверка шва: с ней картинка должна совпасть с продуктом бит-в-бит.",
    knobs: &[],
    inputs: &[],
    access: MosaicStageAccess::InPlace,
};

/// Строка реестра.
pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create,
};

/// Пустая стадия (объектов GPU нет).
#[derive(Debug, Default)]
pub struct Passthrough;

fn create(_setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    Ok(Box::new(Passthrough))
}

impl MosaicStage for Passthrough {
    fn access(&self) -> MosaicStageAccess {
        STAGE.access
    }

    fn check(&self, _frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        Ok(())
    }

    fn record(
        &mut self,
        _command_buffer: ash::vk::CommandBuffer,
        _frame: &MosaicStageFrame<'_>,
    ) -> Result<(), QualityError> {
        // Намеренно пусто: см. модуль.
        Ok(())
    }

    fn release_slot_after_fence(&mut self, _frame_slot: usize) -> Result<(), QualityError> {
        Ok(())
    }
}

impl LabStage for Passthrough {
    fn descriptor(&self) -> &'static StageDescriptor {
        &STAGE
    }

    fn apply_knobs(&mut self, _knobs: &StageKnobs) {}

    fn reset_memory(&mut self, _reason: MemoryReset) {}

    fn memory_state(&self) -> StageMemoryState {
        StageMemoryState::Stateless
    }
}
