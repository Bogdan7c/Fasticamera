//! Прочитанный журнал в виде, удобном повтору: записи слоя `stabilization`, разложенные по экземплярам.
//!
//! Записи читаются типами `frame-journal` (E33). Порядок записей ВНУТРИ полосы слоя сохраняется, а порядок
//! между полосой и основной очередью не гарантирован (`stab_config` едет по основной очереди), поэтому настройки
//! лежат отдельно и привязываются к экземпляру по номеру.

use std::collections::BTreeMap;

use frame_journal::record::{
    StabConfigReason, StabConfigRecord, StabControlRecord, StabFrameRecord, StabGridRecord, StabInputRecord,
};
use serde::Serialize;

use crate::gyro_pool::GyroPool;

/// Нужные повтору поля заголовка журнала (остальное повтор не читает).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeaderInfo {
    /// Версия схемы журнала.
    pub schema: Option<u32>,
    /// Включённые слои.
    pub layers: Vec<String>,
    /// Писалась ли полная сетка (`stab_grid`).
    pub stab_full_grid: bool,
}

/// Событие потери записей на полосе слоя `stabilization`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LaneLoss {
    /// Метка журнала в момент записи события, нс.
    pub t_ns: u64,
    /// Сколько записей потеряно.
    pub count: u64,
}

/// Кадр, поданный в стабилизатор, и управляющие вызовы, случившиеся перед его подачей.
#[derive(Debug, Clone)]
pub struct InputEntry {
    /// Запись `stab_input`.
    pub record: StabInputRecord,
    /// Записи `stab_control` с `before_frame_id` этого кадра, в порядке файла.
    pub controls_before: Vec<StabControlRecord>,
}

/// Записи одного экземпляра стабилизатора.
#[derive(Debug, Clone, Default)]
pub struct InstanceLog {
    /// Номер экземпляра.
    pub instance: u32,
    /// Подачи кадров в порядке журнала.
    pub inputs: Vec<InputEntry>,
    /// Выходные кадры (`stab_frame`) в порядке журнала.
    pub frames: Vec<StabFrameRecord>,
    /// Полные сетки по `frame_id` выходного кадра.
    pub grids: BTreeMap<u64, StabGridRecord>,
    /// Управляющие записи, чей кадр в журнале не нашёлся (например, `flush` после последнего кадра).
    pub trailing_controls: Vec<StabControlRecord>,
}

/// Весь журнал.
#[derive(Debug, Default)]
pub struct JournalLog {
    /// Заголовок, если он прочитан.
    pub header: Option<HeaderInfo>,
    /// Есть ли итоговая строка `footer` (нет — журнал оборван).
    pub footer_present: bool,
    /// Последняя строка файла оборвана и пропущена.
    pub truncated_tail: bool,
    /// Строки других видов, пропущенные как не относящиеся к стабилизации.
    pub skipped_lines: usize,
    /// Записи `stab_config` в порядке файла.
    pub configs: Vec<StabConfigRecord>,
    /// Экземпляры по номеру.
    pub instances: BTreeMap<u32, InstanceLog>,
    /// Сырые отсчёты гироскопа.
    pub gyro: GyroPool,
    /// События потери записей на полосе `stabilization`.
    pub lane_losses: Vec<LaneLoss>,
}

impl JournalLog {
    /// Настройки экземпляра: запись `created`, если она есть, иначе первая попавшаяся (журнал мог начаться
    /// уже после создания стабилизатора, тогда есть только запись старта записи).
    pub fn config_of(&self, instance: u32) -> Option<&StabConfigRecord> {
        self.configs_of(instance)
            .find(|config| config.reason == StabConfigReason::Created)
            .or_else(|| self.configs_of(instance).next())
    }

    /// Все настройки экземпляра (для проверки, что они не менялись за жизнь экземпляра).
    pub fn configs_of(&self, instance: u32) -> impl Iterator<Item = &StabConfigRecord> {
        self.configs.iter().filter(move |config| config.instance == instance)
    }
}

/// Накопитель записей экземпляра при чтении: управление привязывается к кадрам в конце, когда видны все кадры.
#[derive(Default)]
pub(crate) struct InstanceAccumulator {
    pub inputs: Vec<StabInputRecord>,
    pub frames: Vec<StabFrameRecord>,
    pub grids: BTreeMap<u64, StabGridRecord>,
    pub controls: Vec<StabControlRecord>,
}

impl InstanceAccumulator {
    /// Привязывает управление к кадрам по `before_frame_id`: к первой подаче кадра с таким номером.
    pub(crate) fn finish(self, instance: u32) -> InstanceLog {
        let mut first_index_of_frame: BTreeMap<u64, usize> = BTreeMap::new();
        for (index, input) in self.inputs.iter().enumerate() {
            first_index_of_frame.entry(input.frame_id).or_insert(index);
        }
        let mut inputs: Vec<InputEntry> = self
            .inputs
            .into_iter()
            .map(|record| InputEntry {
                record,
                controls_before: Vec::new(),
            })
            .collect();
        let mut trailing_controls = Vec::new();
        for control in self.controls {
            match first_index_of_frame.get(&control.before_frame_id) {
                Some(&index) => inputs[index].controls_before.push(control),
                None => trailing_controls.push(control),
            }
        }
        InstanceLog {
            instance,
            inputs,
            frames: self.frames,
            grids: self.grids,
            trailing_controls,
        }
    }
}
