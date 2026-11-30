//! Ворота DN13: профиль телефона годен, если измеренная дисперсия расходится с профилем не более чем на
//! допуск на каждой населённой корзине рабочего диапазона сигнала.
//!
//! Отклонение корзины — `|измерено / профиль − 1|`, где обе суммы взяты по одним и тем же пикселям (у
//! которых профиль есть). Измеренная дисперсия сравнивается КАК ЕСТЬ (её видит шумодав, и квантование в ней
//! уже содержится); отдельным числом считается отклонение для случая, когда профиль квантование не
//! включает: из измеренной дисперсии вычитается `1/12 DN²` в нормированных единицах.

use noise_model::QuadPosition;

use crate::binning::{BinKey, BinLevel, BinSet, BinSums};
use crate::report::{GateOutcome, GateVerdict, NoDataReason};
use crate::settings::AnalysisSettings;

/// Почему профиля нет у корзин группы.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileUnavailability {
    /// Профиля в кадрах нет.
    Absent,
    /// Профиль отвергнут (причина словами).
    Rejected(String),
    /// Модель из таблицы недоступна (камеры нет в таблице, ISO вне таблицы; причина словами).
    Other(String),
}

/// Вход ворот одной позиции.
pub struct GateInputs<'a> {
    /// Корзины опорных областей группы.
    pub bins: &'a BinSet,
    /// Позиция квадрата.
    pub position: QuadPosition,
    /// Дисперсия квантования в нормированных единицах этой позиции.
    pub quantization_variance: f64,
    /// Что сказать, если ни у одной корзины нет пикселей с профилем.
    pub unavailability: Option<ProfileUnavailability>,
}

/// Население корзины, достаточное для ворот: пиксели с профилем.
fn is_populated(sums: &BinSums, settings: &AnalysisSettings) -> bool {
    sums.profile_pixels >= settings.min_pixels_per_bin
}

/// Ворота позиции.
pub fn gate_position(inputs: &GateInputs<'_>, settings: &AnalysisSettings) -> GateOutcome {
    let has_profile_pixels = inputs
        .bins
        .of_position(inputs.position)
        .any(|(_, sums)| sums.profile_pixels > 0);
    if !has_profile_pixels {
        return match &inputs.unavailability {
            Some(ProfileUnavailability::Rejected(reason)) => GateOutcome::ProfileRejected { reason: reason.clone() },
            Some(ProfileUnavailability::Other(reason)) => GateOutcome::ModelUnavailable { reason: reason.clone() },
            Some(ProfileUnavailability::Absent) | None => GateOutcome::ProfileAbsent,
        };
    }
    let mut worst: Option<(f64, f64, f64)> = None;
    for (key, sums) in inputs.bins.of_position(inputs.position) {
        if !is_populated(sums, settings) || sums.profile_predicted_sum <= 0.0 {
            continue;
        }
        let signal = sums.mean_signal();
        if !in_working_range(key.level, signal, settings) {
            continue;
        }
        let deviation = (sums.profile_measured_sum / sums.profile_predicted_sum - 1.0).abs();
        let without_quantization = ((sums.profile_measured_sum
            - sums.profile_pixels as f64 * inputs.quantization_variance)
            / sums.profile_predicted_sum
            - 1.0)
            .abs();
        if worst.is_none_or(|(max, _, _)| deviation > max) {
            worst = Some((deviation, without_quantization, signal));
        }
    }
    match worst {
        None => GateOutcome::NoData {
            reason: NoDataReason::NoBinsInWorkingRange,
        },
        Some((max_deviation, max_deviation_without_quantization, worst_signal)) => {
            if max_deviation <= settings.gate_tolerance {
                GateOutcome::Pass {
                    max_deviation,
                    max_deviation_without_quantization,
                    worst_signal,
                }
            } else {
                GateOutcome::Fail {
                    max_deviation,
                    max_deviation_without_quantization,
                    worst_signal,
                }
            }
        }
    }
}

/// Рабочий диапазон сигнала ворот. Тёмная корзина — всегда внутри: её средний сигнал из-за шума и
/// сдвига чёрного может лежать чуть ниже нуля, но именно она меряет шум чтения.
fn in_working_range(level: BinLevel, signal: f64, settings: &AnalysisSettings) -> bool {
    level == BinLevel::Dark || (settings.working_range_min..=settings.working_range_max).contains(&signal)
}

/// Корзина населена и лежит в рабочем диапазоне: те же правила, что у ворот.
pub fn bin_in_working_range(key: &BinKey, sums: &BinSums, settings: &AnalysisSettings) -> bool {
    is_populated(sums, settings) && in_working_range(key.level, sums.mean_signal(), settings)
}

/// Вердикт по набору исходов: провал важнее неполноты, неполнота важнее прохода.
pub fn verdict_of<'a>(outcomes: impl IntoIterator<Item = &'a GateOutcome>) -> GateVerdict {
    let mut verdict = GateVerdict::Pass;
    for outcome in outcomes {
        match outcome {
            GateOutcome::Fail { .. } => return GateVerdict::Fail,
            GateOutcome::Pass { .. } => {}
            GateOutcome::NoData { .. }
            | GateOutcome::ProfileAbsent
            | GateOutcome::ProfileRejected { .. }
            | GateOutcome::ModelUnavailable { .. } => {
                verdict = GateVerdict::Incomplete;
            }
        }
    }
    verdict
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;
