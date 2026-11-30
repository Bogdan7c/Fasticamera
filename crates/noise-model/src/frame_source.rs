//! Единый источник модели шума: потребитель зовёт один метод и получает одинаковый вид модели
//! независимо от того, откуда она (профиль телефона или своя таблица устройства).

use std::sync::Arc;

use camera_contract::frame_passport::NoiseProfile;
use camera_contract::ids::CameraId;

use crate::model::NoiseModel;
use crate::source::{
    NoiseModelProvenance, NoiseModelResolution, ProfilePlausibility, ProfileRejection, resolve_phone_profile,
};
use crate::table::{DeviceNoiseTable, TableLookup};

/// Что известно о кадре для выбора модели.
#[derive(Debug, Clone, Copy)]
pub struct FrameNoiseFacts<'a> {
    /// Камера кадра.
    pub camera: &'a CameraId,
    /// ISO кадра (`SENSOR_SENSITIVITY`).
    pub iso: u32,
    /// Профиль шума из результата кадра (`None` — HAL не отдал).
    pub phone_profile: Option<&'a NoiseProfile>,
}

/// Откуда брать модель.
#[derive(Debug, Clone)]
pub enum NoiseModelSource {
    /// Профиль телефона с проверкой правдоподобия.
    PhoneProfile(ProfilePlausibility),
    /// Своя таблица устройства.
    DeviceTable(Arc<DeviceNoiseTable>),
}

/// Единый исход получения модели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoiseModelOutcome {
    /// Модель готова.
    Ready {
        /// Сама модель.
        model: NoiseModel,
        /// Откуда она.
        provenance: NoiseModelProvenance,
    },
    /// Модели нет; причина различима. Что делать дальше — решает потребитель.
    Unavailable(NoModelReason),
}

/// Почему модели нет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoModelReason {
    /// В кадре нет профиля телефона.
    ProfileAbsent,
    /// Профиль телефона отвергнут проверкой правдоподобия.
    ProfileRejected(ProfileRejection),
    /// В таблице нет такой камеры.
    CameraNotInTable,
    /// ISO кадра вне диапазона таблицы камеры.
    IsoOutsideTable {
        /// Наименьший ISO таблицы.
        min: u32,
        /// Наибольший ISO таблицы.
        max: u32,
    },
}

impl NoiseModelSource {
    /// Модель для кадра по правилам источника.
    pub fn resolve(&self, facts: &FrameNoiseFacts<'_>) -> NoiseModelOutcome {
        match self {
            Self::PhoneProfile(plausibility) => match resolve_phone_profile(facts.phone_profile, plausibility) {
                NoiseModelResolution::Ready { model, provenance } => NoiseModelOutcome::Ready { model, provenance },
                NoiseModelResolution::ProfileAbsent => NoiseModelOutcome::Unavailable(NoModelReason::ProfileAbsent),
                NoiseModelResolution::ProfileRejected(rejection) => {
                    NoiseModelOutcome::Unavailable(NoModelReason::ProfileRejected(rejection))
                }
            },
            Self::DeviceTable(table) => match table.noise_at(facts.camera, facts.iso) {
                TableLookup::Found { model, fit } => NoiseModelOutcome::Ready {
                    model,
                    provenance: NoiseModelProvenance::DeviceTable { fit },
                },
                TableLookup::CameraNotInTable => NoiseModelOutcome::Unavailable(NoModelReason::CameraNotInTable),
                TableLookup::IsoOutsideTable { min, max } => {
                    NoiseModelOutcome::Unavailable(NoModelReason::IsoOutsideTable { min, max })
                }
            },
        }
    }
}

#[cfg(test)]
#[path = "frame_source_tests.rs"]
mod tests;
