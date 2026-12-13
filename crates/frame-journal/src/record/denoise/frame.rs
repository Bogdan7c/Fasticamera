//! `denoise_frame`: решение шумодава по одному ОТПРАВЛЕННОМУ шагу (слой `denoise`, сессия 04).
//!
//! Запись пишется после успешной отправки шага (при откате отправки её нет), ключ — `seq`, `sensor_ns`, `slot`.
//! Все поля — значения фиксированного размера без кучи: запись едет по полосе `processing` без аллокации.
//! Необязательное поле без значения в строку не пишется. Число, которое не конечно (`NaN`, `±Inf`), `serde_json`
//! пишет как `null` («нет значения»): запись остаётся, а испорченное число видно.

use serde::Serialize;

use super::vocab::{
    DenoiseAnchorMissing, DenoiseContext, DenoiseFoldAlignment, DenoiseNoiseSource, DenoiseOutcome,
    DenoisePlannedGpuMode, DenoisePolicyState, DenoiseResetCause, DenoiseRestartReason, DenoiseSpatialMode,
    DenoiseStrength,
};
use crate::record::StaticLabel;

/// Какие слои шумодава включены (`policy.layers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DenoiseLayersOn {
    /// Слой горячих пикселей.
    pub hot_pixels: bool,
    /// Временной слой (память кадров).
    pub temporal: bool,
    /// Совмещение кадров перед сложением.
    pub alignment: bool,
    /// Режим пространственного слоя.
    pub spatial: DenoiseSpatialMode,
}

/// Политика шумодава на кадре (`policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DenoisePolicy {
    pub state: DenoisePolicyState,
    pub context: DenoiseContext,
    pub strength: DenoiseStrength,
    pub layers: DenoiseLayersOn,
}

/// Почему память начата заново (`restart`). Только у кадров с исходом `restarted`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseRestart {
    pub reason: DenoiseRestartReason,
    /// Причина сброса, известная владельцу кадра (E37): пересоздание шумодава (`recreated_*`, тогда `reason` у
    /// учёта — `first_frame`) или ЗАПРОС сброса, сохранённый для этого кадра (не причина из учёта). Нет — причины
    /// снаружи не было (например, настоящий первый кадр или потеря движения).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<DenoiseResetCause>,
    /// Почему модуль движения не ответил (метка продюсера, `NoMotionReason`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<StaticLabel>,
    /// Журнальный факт: почему нет опоры для совмещения.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_missing: Option<DenoiseAnchorMissing>,
    /// Ожидаемая ошибка ответа у оптической оси, пиксели плоскости (при `motion_unreliable`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_error_px: Option<f32>,
    /// Допуск, с которым сравнивали, пиксели плоскости (при `motion_unreliable`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tolerance_px: Option<f32>,
    /// Почему модели шума нет (метка продюсера, `NoModelReason`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_model: Option<StaticLabel>,
}

/// Как кадр сложен с памятью (`fold`). Только у кадров с исходом `folded`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseFold {
    pub alignment: DenoiseFoldAlignment,
    /// Ожидаемая ошибка совмещения, пиксели плоскости (при `alignment = motion`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_error_px: Option<f32>,
    /// Сколько кадров пропущено между памятью и этим кадром.
    pub skipped_frames: u32,
    /// Совмещение унесено с прошлого кадра вместе с планом зума (сетка перенесена).
    pub grid_carry: bool,
    /// Сколько кадров переносилось, если перенос был.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carried_frames: Option<u32>,
    /// Мягкая пересборка опоры.
    pub soft_rebase: bool,
    /// Кадр повышен до ключевого.
    pub keyframe_promoted: bool,
}

/// Сколько кадров накоплено (`history`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DenoiseHistory {
    /// Кадров в учёте с начала памяти.
    pub frames_held: u32,
    /// Предел накопления.
    pub limit: u32,
}

/// Модель шума кадра (`noise`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseNoise {
    pub source: DenoiseNoiseSource,
    /// ISO кадра, если известен.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iso: Option<u32>,
    /// Выдержка, нс, если известна.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_ns: Option<i64>,
    /// Дробовой шум по четырём каналам мозаики; нет модели — поля нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shot: Option<[f32; 4]>,
    /// Шум чтения по четырём каналам мозаики; нет модели — поля нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<[f32; 4]>,
    /// Поправка на усреднение накопленных кадров; нет модели — поля нет.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub averaging_factor: Option<f32>,
}

/// Ручки временного слоя (`knobs.temporal`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseTemporalKnobs {
    pub strength: f32,
    pub strictness_sigmas: f32,
    pub shadow_strictness: f32,
    pub shadow_level: f32,
}

/// Ручки пространственного слоя (`knobs.spatial`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseSpatialKnobs {
    pub luma: f32,
    pub chroma: f32,
    pub shadow_boost: f32,
    pub fresh_boost: f32,
    pub detail_preserve: f32,
}

/// Ручки шумодава (`knobs`): пространственных нет, пока слой выключен.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseKnobs {
    pub temporal: DenoiseTemporalKnobs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spatial: Option<DenoiseSpatialKnobs>,
}

/// Запись `denoise_frame`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DenoiseFrameRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Слот кольца шагов (общий ключ со сводками шейдеров).
    pub slot: u32,
    pub policy: DenoisePolicy,
    pub outcome: DenoiseOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<DenoiseRestart>,
    /// Почему временной слой отказался записывать кадр (метка продюсера, `TemporalRefusal`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<StaticLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fold: Option<DenoiseFold>,
    pub history: DenoiseHistory,
    /// Режим, запланированный по взгляду CPU ДО возможной правки на GPU. Поля нет, если GPU-прохода временного слоя
    /// не планировалось (отказ, сбой, «кадра ещё нет», обход шумодава): «сложение» без прохода было бы ложью.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_gpu_mode: Option<DenoisePlannedGpuMode>,
    pub noise: DenoiseNoise,
    pub knobs: DenoiseKnobs,
}
