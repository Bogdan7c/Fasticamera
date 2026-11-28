//! Настройки экспозиции: защита от мерцания, шаг и размах EV.

use serde::{Deserialize, Serialize};

/// Защита от мерцания ламп одним пунктом: политика и частота сети вместе (решение 346).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlickerProtection {
    /// Выкл — умолчание (решение 77).
    #[default]
    Off,
    /// Сеть 50 Гц.
    #[serde(rename = "mains_50_hz")]
    Mains50Hz,
    /// Сеть 60 Гц.
    #[serde(rename = "mains_60_hz")]
    Mains60Hz,
}

/// Шаг ручки EV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvStep {
    /// 1/3 стопа — умолчание.
    #[default]
    Third,
    /// 1/2 стопа.
    Half,
    /// Целый стоп.
    Whole,
}

/// Размах ручки EV в обе стороны.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvRange {
    /// ±2 стопа — умолчание.
    #[default]
    TwoStops,
    /// ±3 стопа.
    ThreeStops,
}

/// Группа «Экспозиция».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ExposureSettings {
    /// Защита от мерцания.
    pub flicker: FlickerProtection,
    /// Шаг EV.
    pub ev_step: EvStep,
    /// Размах EV.
    pub ev_range: EvRange,
}
