//! Группа «Debug»: отладочные возможности приложения (план `flight-recorder`, решения FR16–FR19).
//!
//! В группе: тумблер «чёрного ящика» (покадровый журнал записи), выбор слоёв журнала (`debug_layers`), сетка зон
//! сводки шейдера (`debug_grid`) и подробность сетки искажения стабилизатора (`debug_warp_grid`). Слой появляется в настройках вместе со своей сессией (FR17): тумблер не обещает
//! того, чего ещё нет.

use serde::{Deserialize, Serialize};

use crate::debug_grid::SummaryGridSetting;
use crate::debug_layers::DebugLayerSelection;
use crate::debug_warp_grid::WarpGridSetting;

/// Включён ли журнал «чёрного ящика» (Flight Recorder). Включённый журнал замедляет приложение (E18), поэтому
/// умолчание — выключен, а на экране камеры, пока он включён, виден значок «Debug» (FR18).
///
/// `[ПРИМЕНЯЕТСЯ: со следующей записи]` — владелец журнала сам откладывает смену до начала следующей записи;
/// для настроек это `ApplyMoment::Immediately` (снимок меняется сразу, откладывание — не их забота).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlightRecorderSwitch {
    /// Журнал выключен — умолчание.
    #[default]
    Off,
    /// Журнал включён.
    On,
}

impl FlightRecorderSwitch {
    /// Включён ли журнал (намерение вместо сравнения с вариантом на месте вызова).
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Группа «Debug». Файл без группы (настройки до этой сессии) читается с умолчанием, схема файла не меняется.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DebugSettings {
    /// Журнал «чёрного ящика».
    pub flight_recorder: FlightRecorderSwitch,
    /// Какие слои пишет журнал (FR12). Умолчание — все выключены, пишется только основа (FR23).
    pub layers: DebugLayerSelection,
    /// Сетка зон сводки шейдера (FR21): одна на все слои, умолчание 4×4.
    pub summary_grid: SummaryGridSetting,
    /// Подробность сетки искажения стабилизатора (FR30): сводка или полная сетка каждого кадра. Действует только
    /// вместе со слоем «Stabilization & Gyro»; умолчание — сводка.
    pub warp_grid: WarpGridSetting,
}

impl DebugSettings {
    /// Те же настройки с другим положением тумблера журнала; слои, сетки и подробность сетки искажения не трогаются.
    pub const fn with_recorder(self, flight_recorder: FlightRecorderSwitch) -> Self {
        Self {
            flight_recorder,
            ..self
        }
    }
}
