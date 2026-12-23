//! Читаемая форма записей-входов: владеющие типы, в которые читатель входов разбирает строки журнала.
//!
//! Писательские типы (`ActionRecord`, `CameraFrameRecord` …) читать нельзя: у них `&'static str`-метки и смешанные
//! поля. Здесь — зеркало ровно тех видов, что названы входами ([`super::InputKind`]), с владеющими строками. Решений
//! нынешних алгоритмов в этом модуле нет и быть не должно: читатель входов разбирает только входы (E133, E141).
//!
//! Числа с плавающей точкой читаются по правилу журнала «не число → `null` → `NaN`» (модуль `scalar` слоя
//! `stabilization`): запись с испорченным числом читается целиком, а не отвергается.

use serde::Deserialize;

use super::anchor::{FrameAnchor, InputCause};
use crate::record::stabilization::scalar::number;
use crate::record::three_a::numbers;
use crate::record::{
    CameraFacing, ExposureTrackingPauseRecord, FollowPause, LensIntentGesture, LensStandbyDemand, LockState,
    ManualValue, MetaState, NormalizedRect, ThermalLevel, TorchModeRecord, TransitionKind, WhiteAxis,
};

/// Привязка к кадру и причина записи, которые несёт действие-вход (E135, E136).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct InputContext {
    /// Кадр, который владелец действия последним обработал в момент приёма.
    #[serde(default)]
    pub after: Option<FrameAnchor>,
    #[serde(default)]
    pub cause: InputCause,
}

/// Действие-вход вместе с контекстом записи.
#[derive(Debug, Clone, PartialEq)]
pub struct InputAction<Body> {
    pub context: InputContext,
    pub body: Body,
}

/// У действия нет собственных полей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct NoFields {}

/// Граница действия записи на шкале сенсора, если известна.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct RecordBoundary {
    #[serde(default)]
    pub boundary_ns: Option<i64>,
}

/// Приход кадра камеры (`camera_frame`): время железа.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CameraFrameInput {
    pub seq: u64,
    pub sensor_ns: i64,
    #[serde(default)]
    pub frame_number: Option<i64>,
    #[serde(default)]
    pub exposure_ns: Option<u64>,
    #[serde(default)]
    pub iso: Option<u32>,
    #[serde(default)]
    pub frame_duration_ns: Option<u64>,
    pub meta: MetaState,
    #[serde(default)]
    pub missing_reason: Option<String>,
}

/// Кадр, вытесненный переполнением очереди (`frame_lost{queue_overflow}`). Ключи необязательны: записи, сделанные до
/// набора «время железа», несли не все.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct QueueOverflowInput {
    #[serde(default)]
    pub seq: Option<u64>,
    #[serde(default)]
    pub sensor_ns: Option<i64>,
}

/// Смена уровня нагрева (событие `thermal_changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ThermalChangedInput {
    pub from: ThermalLevel,
    pub to: ThermalLevel,
}

/// Тап: точка замера и фокуса.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct MeteringPointInput {
    pub request: u64,
    #[serde(with = "numbers::array")]
    pub rect: NormalizedRect,
    pub lock: LockState,
}

/// Компенсация экспозиции, EV.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct ExposureBiasInput {
    #[serde(deserialize_with = "number::deserialize")]
    pub ev: f32,
}

/// Ручные ISO и выдержка (значение или «авто» у каждого); фокус — только если команда его меняла.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct ManualExposureInput {
    pub iso: ManualValue<u32>,
    pub shutter_ns: ManualValue<i64>,
    #[serde(default)]
    pub focus: Option<ManualValue<f32>>,
}

/// Белое взято у источника.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WhiteTakeInput {
    pub source: String,
    pub transition: TransitionKind,
}

/// Включено слежение за белым по источнику.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WhiteFollowInput {
    pub source: String,
}

/// Удерживаемое белое, повторённое в начале файла: значение, которое движок держал, и источник, у которого оно взято.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WhiteHeldInput {
    pub source: String,
    #[serde(deserialize_with = "number::deserialize")]
    pub kelvin: f64,
    #[serde(deserialize_with = "number::deserialize")]
    pub duv: f64,
}

/// Слежение за белым поставлено на паузу или снято с неё.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct WhiteFollowPauseInput {
    pub pause: FollowPause,
}

/// Белое задано руками (температура и оттенок).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct WhiteManualInput {
    #[serde(deserialize_with = "number::deserialize")]
    pub kelvin: f64,
    #[serde(deserialize_with = "number::deserialize")]
    pub duv: f64,
    pub transition: TransitionKind,
}

/// Белое поправлено по одной оси.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct WhiteAdjustInput {
    pub axis: WhiteAxis,
    #[serde(deserialize_with = "number::deserialize")]
    pub value: f64,
    pub transition: TransitionKind,
}

/// Выбран режим фонарика видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct TorchInput {
    pub mode: TorchModeRecord,
}

/// Намерение объектива, как его получил движок.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct LensIntentInput {
    pub facing: CameraFacing,
    #[serde(deserialize_with = "number::deserialize")]
    pub ratio: f32,
    pub gesture: LensIntentGesture,
    /// Спрос экрана на тёплые соседние камеры; нет поля — писатель его не называл.
    #[serde(default)]
    pub standby: Option<LensStandbyDemand>,
}

/// Пауза слежения автоэкспозиции, поставленная человеком.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ExposureTrackingPauseInput {
    pub pause: ExposureTrackingPauseRecord,
}

/// Одно изменение настройки.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SettingChangeInput {
    pub path: String,
    pub value: serde_json::Value,
}

/// Изменение настроек приложения.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SettingsChangeInput {
    pub changes: Vec<SettingChangeInput>,
}

/// Действующие настройки целиком.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SettingsStateInput {
    pub settings: serde_json::Value,
    #[serde(default)]
    pub pinned: Vec<String>,
    #[serde(default)]
    pub cause: InputCause,
}

/// Рецепт вида картинки.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LookRecipeInput {
    pub recipe: serde_json::Value,
    #[serde(default)]
    pub fingerprint: Option<u64>,
    #[serde(default)]
    pub cause: InputCause,
}
