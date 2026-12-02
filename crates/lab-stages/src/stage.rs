//! Контракт лабораторной стадии: стадия над мозаикой ([`MosaicStage`] из `isp-vulkan`) плюс описание себя,
//! приём ручек и сброс памяти.
//!
//! # Инварианты
//! * Смена ручки не пересобирает шейдеры: числа уходят в push-константы или uniform стадии
//!   ([`LabStage::apply_knobs`] не создаёт объектов Vulkan).
//! * Память прошлых кадров стадия держит сама и сбрасывает по [`MemoryReset`] или при смене поколения потока.
//!   Несовпавшее не подмешивается (инвариант 3 плана `denoise`).

use ash::vk;
use gpu_vulkan::context::GpuContext;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, QualityError};

use crate::choice::ChoiceId;
use crate::descriptor::StageDescriptor;
use crate::facts::{ChainCountInput, MotionDemand, StageCountMap, StageFrameFacts, StageFrameOutcome};
use crate::knob::{KnobId, KnobValue, StageKnobValue};

/// Почему память стадии сброшена.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryReset {
    /// Перемотка серии: следующий кадр не сосед прошлому. Продукт так же сбросит память при смене потока.
    Seek,
    /// Стадия была выключена и снова включена: её память старше пропущенных кадров.
    Reenabled,
    /// Пользователь попросил начать заново.
    Requested,
}

/// Что сейчас в памяти стадии (для строки состояния окна и тестов).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageMemoryState {
    /// Стадия памяти не держит.
    Stateless,
    /// Памяти нет: следующий кадр её начнёт.
    Empty,
    /// В памяти сложено `frames` кадров подряд.
    Holding {
        /// Сколько кадров вошло в память с последнего сброса.
        frames: u64,
    },
}

/// Проверенные значения ручек одной стадии (по описанию стадии, в порядке её ручек).
#[derive(Debug, Clone, PartialEq)]
pub struct StageKnobs {
    values: Vec<(KnobId, StageKnobValue)>,
}

impl StageKnobs {
    /// Значения по умолчанию всех ручек стадии.
    pub fn defaults(descriptor: &StageDescriptor) -> Self {
        Self {
            values: descriptor
                .knobs
                .iter()
                .map(|knob| (knob.id(), knob.default_value()))
                .collect(),
        }
    }

    /// Значение ручки любого рода; `None` — у стадии такой ручки нет (дефект вызывающего, не пользователя).
    pub fn get(&self, knob: KnobId) -> Option<StageKnobValue> {
        self.values.iter().find(|(id, _)| *id == knob).map(|(_, value)| *value)
    }

    /// Число числовой ручки; `None` — такой ручки нет или она — выбор.
    pub fn value(&self, knob: KnobId) -> Option<KnobValue> {
        match self.get(knob)? {
            StageKnobValue::Number(value) => Some(value),
            StageKnobValue::Choice(_) => None,
        }
    }

    /// Выбранная возможность ручки-выбора; `None` — такой ручки нет или она числовая.
    pub fn choice(&self, knob: KnobId) -> Option<ChoiceId> {
        match self.get(knob)? {
            StageKnobValue::Choice(option) => Some(option),
            StageKnobValue::Number(_) => None,
        }
    }

    /// Все значения в порядке ручек стадии.
    pub fn iter(&self) -> impl Iterator<Item = (KnobId, StageKnobValue)> + '_ {
        self.values.iter().copied()
    }

    /// Меняет значение уже проверенной ручки (проверку делает [`crate::SettingsSet`]).
    pub(crate) fn set(&mut self, knob: KnobId, value: StageKnobValue) {
        if let Some(slot) = self.values.iter_mut().find(|(id, _)| *id == knob) {
            slot.1 = value;
        }
    }
}

/// Лабораторная стадия (см. модуль).
pub trait LabStage: MosaicStage {
    /// Описание стадии (то же, что в реестре).
    fn descriptor(&self) -> &'static StageDescriptor;

    /// Новые значения ручек (уже проверены набором). Без объектов Vulkan и без пересборки шейдеров.
    fn apply_knobs(&mut self, knobs: &StageKnobs);

    /// Сбрасывает память прошлых кадров; стадия без памяти ничего не делает.
    fn reset_memory(&mut self, reason: MemoryReset);

    /// Что сейчас в памяти.
    fn memory_state(&self) -> StageMemoryState;

    /// Какое движение камеры нужно стадии в следующем кадре (по её ручке совмещения). Владелец цепочки спрашивает
    /// только стадии, объявившие [`crate::StageInput::CameraMotion`]; по умолчанию движение не нужно.
    fn motion_demand(&self) -> MotionDemand {
        MotionDemand::None
    }

    /// Факты следующего кадра (до `check`/`record` шва). Стадии без входов сверх мозаики они не нужны: по
    /// умолчанию ничего не делает.
    fn prepare_frame(&mut self, _facts: &StageFrameFacts<'_>) {}

    /// Что стадия сделала с последним записанным кадром. По умолчанию стадия об этом не рассказывает.
    fn frame_outcome(&self) -> StageFrameOutcome {
        StageFrameOutcome::NotReported
    }

    /// Карта «сколько кадров сложилось» последнего записанного кадра (`None` — у стадии её нет или кадров не было).
    fn count_map(&self) -> Option<StageCountMap<'_>> {
        None
    }

    /// Запись кадра в цепочке стадий с возможным входом карты накопления от временного слоя.
    /// По умолчанию вызывает [`MosaicStage::record`].
    fn record_in_chain(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        _count_input: ChainCountInput<'_>,
    ) -> Result<(), QualityError> {
        self.record(command_buffer, frame)
    }

    /// Начала ли стадия опорную память заново на последнем записанном кадре (сигнал владельцу
    /// совмещения `StageMotionFeed` обновить кадр-якорь).
    fn anchor_restarted_last_frame(&self) -> bool {
        false
    }
}

/// Что нужно стадии, чтобы создать свои объекты GPU.
#[derive(Debug, Clone, Copy)]
pub struct StageGpuSetup<'a> {
    /// Контекст GPU цепочки.
    pub context: &'a GpuContext,
    /// Размер плоскости мозаики (полезная область кадра).
    pub extent: vk::Extent2D,
    /// Слотов кадра у цепочки.
    pub frame_slots: usize,
}
