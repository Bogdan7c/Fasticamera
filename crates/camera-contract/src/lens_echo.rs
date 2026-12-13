//! Что объектив сообщил в результате кадра: режим оптической стабилизации (OIS) и фокусное расстояние.
//!
//! Решение E30 журнала полёта: камера **не меняет запросы ради журнала**, а читает из ответа то, что он
//! и так отдаёт (`ACAMERA_LENS_OPTICAL_STABILIZATION_MODE`, `ACAMERA_LENS_FOCAL_LENGTH`). Эти два значения
//! нужны, чтобы по журналу было видно, работала ли оптика вместе с нашей цифровой стабилизацией и на каком
//! фокусном расстоянии снят кадр.
//!
//! Правило результата то же, что у остальных ключей: HAL ключ не отдал — `None` (не ошибка).
//! Формат записи обратно совместим: пустое эхо не пишется вовсе, а старые файлы без него читаются как пустое.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Режим OIS, который HAL указал в результате кадра (`ACAMERA_LENS_OPTICAL_STABILIZATION_MODE`).
///
/// Это эхо ответа, а не наше намерение (оно — `control::OpticalStabilizationControl`): HAL может
/// сообщить режим, которого мы не просили (вендорский режим по умолчанию).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpticalStabilizationEcho {
    /// Линза не стабилизируется (`..._MODE_OFF`).
    Off,
    /// Линза стабилизируется (`..._MODE_ON`).
    On,
    /// Код, которого мы не знаем (вендорский или появившийся в новой версии Android): сохраняем как есть,
    /// чтобы журнал не терял факт, а не выдумываем ему имя.
    Other(u8),
}

/// Фокусное расстояние объектива на кадре, миллиметры (`ACAMERA_LENS_FOCAL_LENGTH`).
///
/// Инвариант: конечное и строго положительное число. HAL с нулём, отрицательным или нечисловым значением
/// непригоден — его не превращаем в «0 мм», а считаем нечитаемым ключом (см. `camera-android`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct FocalLengthMm(f32);

/// Значение не годится как фокусное расстояние.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
#[error("фокусное расстояние должно быть конечным и больше нуля, получено {millimeters}")]
pub struct InvalidFocalLength {
    pub millimeters: f32,
}

impl FocalLengthMm {
    /// Фокусное расстояние в миллиметрах; `None` для нуля, отрицательных и нечисловых значений.
    pub fn new(millimeters: f32) -> Option<Self> {
        (millimeters.is_finite() && millimeters > 0.0).then_some(Self(millimeters))
    }

    pub fn millimeters(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for FocalLengthMm {
    type Error = InvalidFocalLength;

    fn try_from(millimeters: f32) -> Result<Self, Self::Error> {
        Self::new(millimeters).ok_or(InvalidFocalLength { millimeters })
    }
}

impl From<FocalLengthMm> for f32 {
    fn from(focal_length: FocalLengthMm) -> Self {
        focal_length.0
    }
}

/// Эхо объектива одного кадра. Пустое (`UNREPORTED`) — HAL не сообщил ничего из двух ключей.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LensResultEcho {
    /// Режим OIS из ответа; `None` — ключа в ответе нет (или он непригоден).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optical_stabilization: Option<OpticalStabilizationEcho>,
    /// Фокусное расстояние из ответа; `None` — ключа в ответе нет (или он непригоден).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focal_length: Option<FocalLengthMm>,
}

impl LensResultEcho {
    /// HAL не сообщил ничего об объективе.
    pub const UNREPORTED: Self = Self {
        optical_stabilization: None,
        focal_length: None,
    };

    /// Пусто ли эхо: по этому признаку пустое эхо не попадает в сериализацию, и записи кадров без этих
    /// ключей остаются побайтно такими же, как до их появления.
    pub fn is_unreported(&self) -> bool {
        *self == Self::UNREPORTED
    }
}

#[cfg(test)]
#[path = "lens_echo_tests.rs"]
mod tests;
