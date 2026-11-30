//! Источник модели шума: откуда модель взялась и можно ли ей верить.
//!
//! Исход различим: профиля нет, профиль отвергнут (с причиной), модель готова. Что делать без модели —
//! решает потребитель; источник только сообщает.

use camera_contract::frame_passport::NoiseProfile;

use crate::model::{ChannelNoise, NoiseModel};
use crate::units::{NoiseField, QuadPosition};

/// Происхождение модели. Enum не исчерпывающий: новый источник добавляется без переделки потребителей
/// (они читают исход с запасной веткой или просто логируют происхождение).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NoiseModelProvenance {
    /// `SENSOR_NOISE_PROFILE` из результата кадра (Camera2).
    PhoneProfile,
    /// Своя таблица устройства: точное совпадение с точкой ISO или интерполяция между соседними.
    DeviceTable {
        /// Как модель получена из точек таблицы.
        fit: crate::table::TableFit,
    },
}

/// Исход получения модели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoiseModelResolution {
    /// Модель готова и правдоподобна.
    Ready {
        /// Сама модель.
        model: NoiseModel,
        /// Откуда она.
        provenance: NoiseModelProvenance,
    },
    /// Профиля в кадре нет (HAL ключ не отдал).
    ProfileAbsent,
    /// Профиль есть, но ему нельзя верить.
    ProfileRejected(ProfileRejection),
}

/// Почему профиль отвергнут: канал, поле и причина.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("профиль шума отвергнут: канал {position:?}, поле {field:?}: {reason:?}")]
pub struct ProfileRejection {
    /// Позиция канала в квадрате 2×2.
    pub position: QuadPosition,
    /// Что именно не так.
    pub field: NoiseField,
    /// Причина.
    pub reason: RejectionReason,
}

/// Причина отказа в доверии к профилю.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RejectionReason {
    /// NaN или бесконечность.
    NotFinite {
        /// Присланное значение.
        value: f64,
    },
    /// Меньше нуля: дисперсия не бывает отрицательной.
    Negative {
        /// Присланное значение.
        value: f64,
    },
    /// Дробовой член `S` равен нулю: «фотонного шума нет» физически не бывает, это признак пустого профиля.
    ZeroShotNoise,
    /// Шум неправдоподобно велик: σ при белом превышает порог настроек.
    ImplausiblyLarge {
        /// σ при `x = 1` (для `Shot`/`Read` — σ одного члена, для `VarianceAtWhite` — всего шума).
        sigma_at_white: f64,
        /// Порог из настроек.
        limit: f64,
    },
}

/// Настройки проверки правдоподобия профиля.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfilePlausibility {
    max_sigma_at_white: f64,
}

/// Порог правдоподобия не конечен или не положителен.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("порог правдоподобия σ при белом должен быть конечным и больше нуля, получено {value}")]
pub struct InvalidPlausibility {
    /// Отвергнутое значение.
    pub value: f64,
}

impl ProfilePlausibility {
    /// Умолчание порога σ при белом: 0,5 нормированного диапазона. У реальных сенсоров σ при белом — доли
    /// процента (OnePlus 11: порядка 0,06 при `S ≈ 0,004`); σ в полдиапазона означает, что кадр — сплошной шум
    /// или профиль испорчен. Порог умышленно щедрый: он ловит мусор, а не «шумноватый» сенсор.
    pub const DEFAULT_MAX_SIGMA_AT_WHITE: f64 = 0.5;

    /// Настройки с заданным порогом σ при белом.
    pub fn with_max_sigma_at_white(max_sigma_at_white: f64) -> Result<Self, InvalidPlausibility> {
        if max_sigma_at_white.is_finite() && max_sigma_at_white > 0.0 {
            Ok(Self { max_sigma_at_white })
        } else {
            Err(InvalidPlausibility {
                value: max_sigma_at_white,
            })
        }
    }

    /// Порог σ при белом.
    pub const fn max_sigma_at_white(&self) -> f64 {
        self.max_sigma_at_white
    }
}

impl Default for ProfilePlausibility {
    fn default() -> Self {
        Self {
            max_sigma_at_white: Self::DEFAULT_MAX_SIGMA_AT_WHITE,
        }
    }
}

/// Модель из профиля телефона (`CaptureColorHints::noise_profile`) с проверкой правдоподобия.
pub fn resolve_phone_profile(
    profile: Option<&NoiseProfile>,
    plausibility: &ProfilePlausibility,
) -> NoiseModelResolution {
    let Some(profile) = profile else {
        return NoiseModelResolution::ProfileAbsent;
    };
    let mut channels = [ChannelNoise { shot: 0.0, read: 0.0 }; QuadPosition::COUNT];
    for (position, (slot, coefficients)) in QuadPosition::all().into_iter().zip(channels.iter_mut().zip(profile.0)) {
        *slot = ChannelNoise {
            shot: coefficients.scale,
            read: coefficients.offset,
        };
        if let Some(rejection) = check_channel(position, *slot, plausibility) {
            return NoiseModelResolution::ProfileRejected(rejection);
        }
    }
    match NoiseModel::from_channels(channels) {
        Ok(model) => NoiseModelResolution::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        },
        // check_channel уже отсёк всё, что не пускает модель; ветка оставлена, чтобы инвариант модели не глотался.
        Err(invalid) => NoiseModelResolution::ProfileRejected(ProfileRejection {
            position: invalid.position,
            field: invalid.field,
            reason: RejectionReason::Negative { value: invalid.value },
        }),
    }
}

/// Проверка одного канала: нечисловое, отрицательное, `S = 0`, неправдоподобно большой шум.
fn check_channel(
    position: QuadPosition,
    channel: ChannelNoise,
    plausibility: &ProfilePlausibility,
) -> Option<ProfileRejection> {
    let reject = |field, reason| {
        Some(ProfileRejection {
            position,
            field,
            reason,
        })
    };
    for (field, value) in [(NoiseField::Shot, channel.shot), (NoiseField::Read, channel.read)] {
        if !value.is_finite() {
            return reject(field, RejectionReason::NotFinite { value });
        }
        if value < 0.0 {
            return reject(field, RejectionReason::Negative { value });
        }
    }
    if channel.shot == 0.0 {
        return reject(NoiseField::Shot, RejectionReason::ZeroShotNoise);
    }
    let limit = plausibility.max_sigma_at_white;
    // σ при белом по каждому члену отдельно и по сумме: так причина называет самое узкое виноватое поле.
    for (field, variance) in [
        (NoiseField::Shot, channel.shot),
        (NoiseField::Read, channel.read),
        (NoiseField::VarianceAtWhite, channel.shot + channel.read),
    ] {
        let sigma_at_white = variance.sqrt();
        if sigma_at_white > limit {
            return reject(field, RejectionReason::ImplausiblyLarge { sigma_at_white, limit });
        }
    }
    None
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
