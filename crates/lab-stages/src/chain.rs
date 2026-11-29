//! Цепочка стадий одного набора настроек: все стадии реестра созданы заранее, включённые идут по порядку.
//!
//! # Почему все стадии создаются сразу
//! Создание стадии — это пайплайн Vulkan (компиляция шейдера). Инвариант сессии 02: смена ручки и включение
//! стадии шейдеры не компилируют. Поэтому цепочка создаёт все стадии реестра один раз, а набор настроек только
//! включает их и ставит ручки ([`StageChain::apply`]).
//!
//! # Шов
//! Цепочка сама — [`MosaicStage`]: цепочку V4 зовут с ней одной. Между включёнными стадиями цепочка ставит
//! барьер «запись → чтение». Нет включённых стадий — [`StageChain::slot`] отдаёт `MosaicStageSlot::Empty`, и
//! цепочка V4 не записывает ни одной лишней команды (картинка как в продукте).

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStageSlot, QualityError};

use crate::descriptor::StageId;
use crate::registry::{StageCreateError, StageRegistry};
use crate::settings::{SettingsSet, StageActivity};
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageMemoryState};

/// Стадия цепочки и её включённость.
struct ChainEntry {
    stage: Box<dyn LabStage>,
    activity: StageActivity,
}

/// Цепочка стадий (см. модуль).
pub struct StageChain {
    entries: Vec<ChainEntry>,
    context: GpuContext,
}

impl std::fmt::Debug for StageChain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stages: Vec<(StageId, StageActivity)> = self
            .entries
            .iter()
            .map(|entry| (entry.stage.descriptor().id, entry.activity))
            .collect();
        write!(formatter, "StageChain({stages:?})")
    }
}

impl StageChain {
    /// Создаёт все стадии реестра (выключенными, с ручками по умолчанию).
    pub fn new(setup: &StageGpuSetup<'_>, registry: &StageRegistry) -> Result<Self, StageCreateError> {
        let entries = registry
            .factories()
            .iter()
            .map(|factory| {
                (factory.create)(setup).map(|stage| ChainEntry {
                    stage,
                    activity: StageActivity::Disabled,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            entries,
            context: setup.context.clone(),
        })
    }

    /// Применяет набор: включённость и ручки каждой стадии. Стадия, которая была выключена и включилась,
    /// начинает память заново ([`MemoryReset::Reenabled`]): её память старше пропущенных кадров.
    ///
    /// Стадия набора, которой нет в цепочке (набор другого реестра), пропускается: набор проверяется по реестру
    /// раньше, при чтении ([`SettingsSet::from_json`]).
    pub fn apply(&mut self, settings: &SettingsSet) {
        for entry in &mut self.entries {
            let Some(stage_settings) = settings.stage(entry.stage.descriptor().id) else {
                continue;
            };
            let was_disabled = entry.activity == StageActivity::Disabled;
            entry.activity = stage_settings.activity();
            if was_disabled && entry.activity == StageActivity::Enabled {
                entry.stage.reset_memory(MemoryReset::Reenabled);
            }
            entry.stage.apply_knobs(stage_settings.knobs());
        }
    }

    /// Сбрасывает память всех стадий (перемотка, запрос пользователя).
    pub fn reset_memory(&mut self, reason: MemoryReset) {
        for entry in &mut self.entries {
            entry.stage.reset_memory(reason);
        }
    }

    /// Есть ли включённые стадии.
    pub fn has_enabled_stages(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.activity == StageActivity::Enabled)
    }

    /// Что подать цепочке V4: себя, если есть включённые стадии, иначе пустой слот (ни одной лишней команды).
    pub fn slot(&mut self) -> MosaicStageSlot<'_> {
        if self.has_enabled_stages() {
            MosaicStageSlot::Stage(self)
        } else {
            MosaicStageSlot::Empty
        }
    }

    /// Состояние памяти каждой стадии (для строки состояния окна).
    pub fn memory_states(&self) -> Vec<(StageId, StageMemoryState)> {
        self.entries
            .iter()
            .map(|entry| (entry.stage.descriptor().id, entry.stage.memory_state()))
            .collect()
    }

    fn enabled(&self) -> impl Iterator<Item = &ChainEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.activity == StageActivity::Enabled)
    }
}

impl MosaicStage for StageChain {
    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        for entry in self.enabled() {
            entry.stage.check(frame)?;
        }
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        let mut first = true;
        for entry in self
            .entries
            .iter_mut()
            .filter(|entry| entry.activity == StageActivity::Enabled)
        {
            // Барьер перед первой стадией ставит цепочка V4; между стадиями — мы.
            if !first {
                record_compute_pass_dependency(&self.context, command_buffer);
            }
            entry.stage.record(command_buffer, frame)?;
            first = false;
        }
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        // Все стадии, а не только включённые: выключенная могла записать кадр в этот слот раньше.
        for entry in &mut self.entries {
            entry.stage.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }
}
