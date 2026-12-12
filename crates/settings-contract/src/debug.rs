//! Группа «Debug»: отладочные возможности приложения (план `flight-recorder`, решения FR16–FR19).
//!
//! Сейчас в группе один тумблер — «чёрный ящик» (покадровый журнал записи). Слои журнала появятся в настройках
//! вместе со своими сессиями (FR17): пока их нет, поле слоя не заводится, чтобы тумблер не обещал того, чего нет.

use serde::{Deserialize, Serialize};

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
}
