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
//!
//! # Режим и буферы
//! Режим цепочки ([`MosaicStage::access`]) считается на каждый кадр по включённым стадиям: есть стадия «чтение
//! соседей» — цепочка просит у цепочки V4 вход, черновик и выход, иначе правит мозаику на месте. Какой буфер
//! получает каждая стадия, решает модуль `chain_route` (пинг-понг без копий); цепочка V4 об этом не знает.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, MosaicStageSlot, NeighbourPlanes, QualityError,
};

use crate::chain_route::{ChainBuffer, StageStep, chain_access, plan_steps};
use crate::descriptor::{StageId, StageInput};
use crate::facts::{ChainCountInput, MotionDemands, StageCountMap, StageFrameFacts, StageFrameOutcome};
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

    /// Какие ответы о движении камеры нужны включённым стадиям в следующем кадре. Спрашиваются только стадии,
    /// объявившие вход [`StageInput::CameraMotion`]: для остальных движение не считается вовсе.
    pub fn motion_demands(&self) -> MotionDemands {
        let mut demands = MotionDemands::default();
        for entry in self.enabled() {
            if entry.stage.descriptor().declares(StageInput::CameraMotion) {
                demands.include(entry.stage.motion_demand());
            }
        }
        demands
    }

    /// Подаёт факты следующего кадра включённым стадиям (до записи кадра). Выключенным не подаёт: их память
    /// при включении начнётся заново ([`MemoryReset::Reenabled`]).
    pub fn prepare_frame(&mut self, facts: &StageFrameFacts<'_>) {
        for entry in &mut self.entries {
            if entry.activity == StageActivity::Enabled {
                entry.stage.prepare_frame(facts);
            }
        }
    }

    /// Что каждая включённая стадия сделала с последним кадром (учебные стадии — `NotReported`).
    pub fn frame_outcomes(&self) -> Vec<(StageId, StageFrameOutcome)> {
        self.enabled()
            .map(|entry| (entry.stage.descriptor().id, entry.stage.frame_outcome()))
            .collect()
    }

    /// Карта «сколько кадров сложилось» первой по порядку включённой стадии, у которой она есть.
    pub fn count_map(&self) -> Option<(StageId, StageCountMap<'_>)> {
        self.enabled()
            .find_map(|entry| entry.stage.count_map().map(|map| (entry.stage.descriptor().id, map)))
    }

    /// Начала ли хоть одна включённая стадия опорную память заново на последнем кадре (сигнал
    /// обновить кадр-якорь прямого совмещения).
    pub fn any_anchor_restarted_last_frame(&self) -> bool {
        self.enabled().any(|entry| entry.stage.anchor_restarted_last_frame())
    }

    fn enabled(&self) -> impl Iterator<Item = &ChainEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.activity == StageActivity::Enabled)
    }

    /// Режимы включённых стадий по порядку цепочки.
    fn enabled_accesses(&self) -> Vec<MosaicStageAccess> {
        self.enabled().map(|entry| entry.stage.access()).collect()
    }

    /// Шаги кадра: буферы каждой включённой стадии. Кадр, разложенный не под режим цепочки, — отказ: стадии
    /// получили бы не те буферы.
    fn plan_for(&self, frame: &MosaicStageFrame<'_>) -> Result<Vec<StageStep>, QualityError> {
        let accesses = self.enabled_accesses();
        let expected = chain_access(&accesses);
        if frame.planes.access() != expected {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "цепочке стадий нужен режим {expected:?}, а кадр разложен под {:?}",
                    frame.planes.access()
                ),
            });
        }
        // Три буфера кадра «чтение соседей» обязаны быть разными: иначе пинг-понг шагов писал бы туда, откуда
        // читает. Проверка дешёвая (сравнение хэндлов) и идёт до первой команды кадра.
        if let MosaicStagePlanes::ReadNeighbours(neighbours) = &frame.planes {
            neighbours.check_distinct()?;
        }
        Ok(plan_steps(&accesses)?)
    }
}

/// Буфер кадра по его роли в цепочке стадий.
fn chain_buffer<'frame>(
    planes: &MosaicStagePlanes<'frame>,
    buffer: ChainBuffer,
) -> Result<&'frame DeviceBuffer, QualityError> {
    match (planes, buffer) {
        (MosaicStagePlanes::InPlace { mosaic }, ChainBuffer::Output) => Ok(mosaic),
        (MosaicStagePlanes::ReadNeighbours(neighbours), ChainBuffer::Input) => Ok(neighbours.input),
        (MosaicStagePlanes::ReadNeighbours(neighbours), ChainBuffer::Scratch) => Ok(neighbours.scratch),
        (MosaicStagePlanes::ReadNeighbours(neighbours), ChainBuffer::Output) => Ok(neighbours.output),
        // Поэлементному кадру одолжена только мозаика; `plan_steps` других буферов для него не назначает.
        (MosaicStagePlanes::InPlace { .. }, ChainBuffer::Input | ChainBuffer::Scratch) => {
            Err(QualityError::InvalidInput {
                what: format!("шагу цепочки стадий нужен буфер {buffer:?}, а кадр поэлементный"),
            })
        }
    }
}

/// Кадр одной стадии цепочки: те же размер, слот и поток, буферы — по шагу.
fn step_frame<'frame>(
    frame: &MosaicStageFrame<'frame>,
    step: StageStep,
) -> Result<MosaicStageFrame<'frame>, QualityError> {
    let planes = match step {
        StageStep::InPlace { buffer } => MosaicStagePlanes::InPlace {
            mosaic: chain_buffer(&frame.planes, buffer)?,
        },
        StageStep::ReadNeighbours { input, scratch, output } => MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
            input: chain_buffer(&frame.planes, input)?,
            scratch: chain_buffer(&frame.planes, scratch)?,
            output: chain_buffer(&frame.planes, output)?,
        }),
    };
    Ok(MosaicStageFrame { planes, ..*frame })
}

impl MosaicStage for StageChain {
    fn access(&self) -> MosaicStageAccess {
        chain_access(&self.enabled_accesses())
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        let steps = self.plan_for(frame)?;
        for (entry, step) in self.enabled().zip(steps) {
            entry.stage.check(&step_frame(frame, step)?)?;
        }
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        let steps = self.plan_for(frame)?;
        let enabled_indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| (entry.activity == StageActivity::Enabled).then_some(idx))
            .collect();
        let mut upstream_temporal_idx: Option<usize> = None;

        for (position, (entry_idx, step)) in enabled_indices.into_iter().zip(steps).enumerate() {
            // Барьер перед первой стадией ставит цепочка V4; между стадиями — мы (запись прошлой стадии видна
            // следующей, а её чтения закончены до перезаписи того же буфера через шаг).
            if position > 0 {
                record_compute_pass_dependency(&self.context, command_buffer);
            }
            let step_frame = step_frame(frame, step)?;
            let (before, at_and_after) = self.entries.split_at_mut(entry_idx);
            let current = &mut at_and_after[0];
            let count_input = match upstream_temporal_idx {
                Some(t_idx) if current.stage.descriptor().declares(StageInput::AccumulationMap) => {
                    match before[t_idx].stage.count_map() {
                        Some(map) => ChainCountInput::Available(map),
                        None => ChainCountInput::Missing,
                    }
                }
                _ => ChainCountInput::SingleFrame,
            };
            current
                .stage
                .record_in_chain(command_buffer, &step_frame, count_input)?;
            if current.stage.descriptor().declares(StageInput::PreviousFrames) {
                upstream_temporal_idx = Some(entry_idx);
            }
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
