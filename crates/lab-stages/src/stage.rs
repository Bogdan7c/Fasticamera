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
use isp_vulkan::quality::MosaicStage;

use crate::descriptor::StageDescriptor;
use crate::knob::{KnobId, KnobValue};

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
    values: Vec<(KnobId, KnobValue)>,
}

impl StageKnobs {
    /// Значения по умолчанию всех ручек стадии.
    pub fn defaults(descriptor: &StageDescriptor) -> Self {
        Self {
            values: descriptor
                .knobs
                .iter()
                .map(|knob| (knob.id, knob.default_value()))
                .collect(),
        }
    }

    /// Значение ручки; `None` — у стадии такой ручки нет (дефект вызывающего, не пользователя).
    pub fn value(&self, knob: KnobId) -> Option<KnobValue> {
        self.values.iter().find(|(id, _)| *id == knob).map(|(_, value)| *value)
    }

    /// Все значения в порядке ручек стадии.
    pub fn iter(&self) -> impl Iterator<Item = (KnobId, KnobValue)> + '_ {
        self.values.iter().copied()
    }

    /// Меняет значение уже проверенной ручки (проверку делает [`crate::SettingsSet`]).
    pub(crate) fn set(&mut self, knob: KnobId, value: KnobValue) {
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
