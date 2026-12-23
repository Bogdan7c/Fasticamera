//! Группа «Debug»: отладочные возможности приложения (план `flight-recorder`, решения FR16–FR19).
//!
//! В группе: тумблер «чёрного ящика» (покадровый журнал записи), выбор слоёв журнала (`debug_layers`), сетка зон
//! сводки шейдера (`debug_grid`), подробность сетки искажения стабилизатора (`debug_warp_grid`) и тумблер записи
//! RAW-сцены (`debug_raw_scene`), тумблер кадров-эталонов сцены (`debug_reference_frames`) и тумблер паузы камеры на время раздачи сцен (`debug_pause_preview`). Слой появляется в настройках вместе со своей сессией (FR17): тумблер не обещает
//! того, чего ещё нет.

use serde::{Deserialize, Serialize};

use crate::debug_grid::SummaryGridSetting;
use crate::debug_layers::DebugLayerSelection;
use crate::debug_pause_preview::PausePreviewSwitch;
use crate::debug_raw_scene::RawSceneSwitch;
use crate::debug_reference_frames::ReferenceFramesSwitch;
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
    /// Запись RAW-сцены вместо видео (FR70). Файл без поля читается с умолчанием «выключено».
    pub raw_scene: RawSceneSwitch,
    /// Кадры-эталоны в RAW-сцене (FR124). Файл без поля читается с умолчанием «выключено».
    pub reference_frames: ReferenceFramesSwitch,
    /// Пауза камеры, пока сцены раздаются по сети (FR106). Файл без поля читается с умолчанием «включено».
    pub pause_preview: PausePreviewSwitch,
}

impl DebugSettings {
    /// Те же настройки с другим положением тумблера журнала; слои, сетки, подробность сетки искажения и тумблер
    /// сцены не трогаются.
    pub const fn with_recorder(self, flight_recorder: FlightRecorderSwitch) -> Self {
        Self {
            flight_recorder,
            ..self
        }
    }
}

impl DebugSettings {
    /// Нужен ли значок «Debug» на экране камеры: включён журнал ИЛИ запись RAW-сцены (FR18, FR70).
    ///
    /// Сцена включает журнал сама, но значок не зависит от того, успело ли приложение его поднять: забытый тумблер
    /// сцены так же искажает впечатление от камеры, как забытый журнал.
    pub const fn shows_debug_badge(self) -> bool {
        self.flight_recorder.is_on() || self.raw_scene.is_on()
    }
}
