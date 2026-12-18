//! Описание датчика «как есть» из платформы: что телефон сам сообщил о датчике.
//!
//! Зачем: сцена хранит описание каждого датчика рядом с отсчётами (FR76, FR89, E80), чтобы порт и
//! будущие алгоритмы не гадали, что за железо дало числа. Поэтому значения здесь не пересчитываются
//! и не «чинятся»: недопустимые значения платформы (`-1` у счётчика FIFO, `i32::MIN` у задержки)
//! остаются такими, как отданы (они документированы в `android/sensor.h`).
//!
//! Чего NDK не отдаёт: версию датчика и максимальный диапазон (`Sensor.getVersion` и
//! `Sensor.getMaximumRange` есть только в Java API), максимальную задержку. Они помечены
//! [`PlatformValue::NotExposedByNdk`] — это честное «NDK этого не даёт», а не ноль.

use serde::{Deserialize, Serialize};

use super::RawSensorKind;
use crate::motion::SensorRate;

/// Значение, которое платформа может не отдавать через NDK.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformValue<T> {
    /// Платформа сообщила значение.
    Reported(T),
    /// В NDK нет вызова, которым это можно прочитать (есть только в Java API).
    NotExposedByNdk,
}

/// Режим отчёта датчика (`ASensor_getReportingMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorReportingMode {
    /// Отсчёты идут с заданной частотой.
    Continuous,
    /// Отсчёт только при изменении значения (датчики света у задней камеры).
    OnChange,
    /// Один отсчёт, затем датчик выключается.
    OneShot,
    /// Событие по особому условию (шаг, значимое движение).
    SpecialTrigger,
    /// Платформа вернула ошибку (`AREPORTING_MODE_INVALID`) или число вне известных.
    Other(i32),
}

impl SensorReportingMode {
    /// Разбирает число платформы (`AREPORTING_MODE_*`: 0 — непрерывный, 1 — по изменению, 2 — разовый, 3 — по условию).
    pub fn from_platform_code(code: i32) -> Self {
        match code {
            0 => Self::Continuous,
            1 => Self::OnChange,
            2 => Self::OneShot,
            3 => Self::SpecialTrigger,
            other => Self::Other(other),
        }
    }
}

/// Какую частоту запросили у датчика и что на самом деле было передано платформе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawSensorRate {
    /// Запрошена частота; платформе передан период 1/частота.
    Hertz(SensorRate),
    /// Частота не задаётся (датчики «по изменению»): датчик включён на частоте платформы по умолчанию
    /// (`ASensorEventQueue_enableSensor`), период не передаётся.
    PlatformDefault,
}

/// Что платформа сообщила о датчике (вызовы `ASensor_get*`), без пересчёта.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorPlatformInfo {
    pub name: String,
    pub vendor: String,
    /// Числовой тип (`ASensor_getType`).
    pub type_code: i32,
    /// Строковый тип (`ASensor_getStringType`), по нему ищутся датчики производителя.
    pub string_type: String,
    /// Дескриптор датчика в платформе (`ASensor_getHandle`); `None` — вызов недоступен.
    pub handle: Option<i32>,
    /// Датчик «будящий» (`ASensor_isWakeUpSensor`): у одного строкового типа бывает и будящий, и обычный.
    pub is_wake_up: bool,
    /// Версия датчика — в NDK нет.
    pub version: PlatformValue<i32>,
    /// Разрешение в единицах датчика (`ASensor_getResolution`).
    pub resolution: f32,
    /// Максимальный диапазон — в NDK нет.
    pub max_range: PlatformValue<f32>,
    /// Минимальная задержка между отсчётами, мкс (`ASensor_getMinDelay`; 0 — датчик не непрерывный).
    pub min_delay_us: i32,
    /// Максимальная задержка между отсчётами — в NDK нет.
    pub max_delay_us: PlatformValue<i32>,
    pub reporting_mode: SensorReportingMode,
    /// Сколько отсчётов помещается в FIFO датчика (`ASensor_getFifoMaxEventCount`; `-1` — недопустимо).
    pub fifo_max_events: i32,
    /// Сколько отсчётов FIFO зарезервировано (`ASensor_getFifoReservedEventCount`; `-1` — недопустимо).
    pub fifo_reserved_events: i32,
}

/// Полное описание подписки: что просили и что платформа сказала о датчике.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawSensorDescription {
    pub kind: RawSensorKind,
    pub requested_rate: RawSensorRate,
    pub platform: SensorPlatformInfo,
}
