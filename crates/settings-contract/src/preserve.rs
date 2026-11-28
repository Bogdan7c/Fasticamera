//! «Сохранять настройки» как в iOS (решение 348): что камера помнит между запусками.
//!
//! Сетка и уровень помнятся всегда (обычные настройки). Aspect, RAW и EV — только если включён
//! тумблер «Сохранять …». Вспышка при запуске всегда Off (решение 160), таймер всегда сбрасывается.

use serde::{Deserialize, Serialize};

use crate::quality::ExposureBiasEv;

/// Помнить ли значение между запусками.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preserve {
    /// Сбрасывать на умолчание при запуске — умолчание (забытый RAW или EV −1 портит кадры).
    #[default]
    Reset,
    /// Помнить.
    Keep,
}

/// Группа тумблеров «Сохранять …».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PreserveSettings {
    /// Сохранять соотношение сторон.
    pub aspect: Preserve,
    /// Сохранять режим RAW.
    pub raw: Preserve,
    /// Сохранять поправку экспозиции.
    pub exposure: Preserve,
}

/// Соотношение сторон кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedAspect {
    /// 4:3 — умолчание.
    #[default]
    FourByThree,
    /// 16:9.
    SixteenByNine,
    /// 1:1.
    Square,
}

/// Режим RAW.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberedRaw {
    /// Выкл — умолчание.
    #[default]
    Off,
    /// Вкл.
    On,
}

/// Текущее состояние съёмки, которое МОЖЕТ запомниться (какие поля реально запомнятся —
/// решают тумблеры [`PreserveSettings`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShootingMemory {
    /// Соотношение сторон.
    pub aspect: RememberedAspect,
    /// Режим RAW.
    pub raw: RememberedRaw,
    /// Поправка экспозиции.
    pub exposure_bias: ExposureBiasEv,
}

/// Что вернуть в камеру при запуске: `None` — поле не сохранялось, берётся умолчание.
/// Это же форма записи в файле: хранится только то, что попросили помнить.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RestoredShooting {
    /// Соотношение сторон.
    pub aspect: Option<RememberedAspect>,
    /// Режим RAW.
    pub raw: Option<RememberedRaw>,
    /// Поправка экспозиции.
    pub exposure_bias: Option<ExposureBiasEv>,
}
