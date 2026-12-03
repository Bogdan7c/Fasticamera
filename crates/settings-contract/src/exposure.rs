//! Настройки экспозиции: защита от мерцания, шаг/размах EV и поведение в темноте.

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

/// Приоритет автоэкспозиции фото в темноте: сначала держать 60 к/с или тянуть выдержку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowLightPrioritySetting {
    /// Держать 60 к/с, поднимая ISO до порога, затем удлинять выдержку — умолчание.
    #[default]
    FrameRateFirst,
    /// Удлинять выдержку раньше подъёма ISO (чище картинка, ниже к/с в темноте).
    ShutterFirst,
}

/// Порог ISO, до которого в режиме `FrameRateFirst` держим номинальную частоту 60 к/с.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowLightIsoThreshold {
    /// Порог ISO 200.
    #[serde(rename = "iso_200")]
    Iso200,
    /// Порог ISO 400.
    #[serde(rename = "iso_400")]
    Iso400,
    /// Порог ISO 800 — умолчание.
    #[serde(rename = "iso_800")]
    #[default]
    Iso800,
    /// Порог ISO 1600.
    #[serde(rename = "iso_1600")]
    Iso1600,
}

impl LowLightIsoThreshold {
    /// Значение ISO для передачи в `camera-core`.
    pub const fn as_iso(self) -> u32 {
        match self {
            Self::Iso200 => 200,
            Self::Iso400 => 400,
            Self::Iso800 => 800,
            Self::Iso1600 => 1_600,
        }
    }
}

/// Максимальная авто-выдержка в фото-режиме при съёмке в темноте (08d).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowLightMaxShutter {
    /// Не длиннее ~1/30 с (33 мс, 30 к/с).
    #[serde(rename = "fps_30")]
    Fps30,
    /// Не длиннее 1/20 с (50 мс, 20 к/с, кратно 50 Гц) — умолчание.
    #[serde(rename = "fps_20")]
    #[default]
    Fps20,
    /// Не длиннее ~1/15 с (67 мс, 15 к/с).
    #[serde(rename = "fps_15")]
    Fps15,
    /// Не длиннее 1/10 с (100 мс, 10 к/с, кратно 50 Гц).
    #[serde(rename = "fps_10")]
    Fps10,
    /// Не длиннее 1/5 с (200 мс, 5 к/с, кратно 50 Гц).
    #[serde(rename = "fps_5")]
    Fps5,
}

impl LowLightMaxShutter {
    /// Длительность потолка авто-выдержки в миллисекундах.
    pub const fn duration_ms(self) -> u32 {
        match self {
            Self::Fps30 => 33,
            Self::Fps20 => 50,
            Self::Fps15 => 67,
            Self::Fps10 => 100,
            Self::Fps5 => 200,
        }
    }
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
    /// Приоритет в темноте (фото-авто).
    pub low_light_priority: LowLightPrioritySetting,
    /// Порог ISO для приоритета к/с.
    pub low_light_iso_threshold: LowLightIsoThreshold,
    /// Потолок авто-выдержки в темноте.
    pub low_light_max_shutter: LowLightMaxShutter,
}
