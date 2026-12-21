//! Питание и батарея: запись основы `power_sample` и типы для заголовка (`power_at_start`).
//!
//! Это ОСНОВА (FR24): пишется всегда при включённом журнале, без слоя. Нагрев — тот же `ThermalLevel`, что у
//! события `thermal_changed`.

use serde::{Deserialize, Serialize};

use super::event::ThermalLevel;

/// Состояние зарядки (по `BatteryManager`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargingState {
    Charging,
    Discharging,
    Full,
    NotCharging,
    /// Система не сообщила состояние.
    Unknown,
}

/// Источник питания (по `BatteryManager`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource {
    Unplugged,
    Ac,
    Usb,
    Wireless,
    Dock,
    /// Система не сообщила источник.
    Unknown,
}

/// Показание монитора нагрева и батареи (≈ раз в 2 с).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PowerSampleRecord {
    pub thermal_status: ThermalLevel,
    /// Запас по нагреву из того же показания монитора; нет — платформа не дала.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headroom: Option<f32>,
    /// Температура батареи, десятые доли °C.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_temp_dc: Option<i16>,
    pub charging: ChargingState,
    pub power_source: PowerSource,
    /// Заряд батареи, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_level_pct: Option<u8>,
}
