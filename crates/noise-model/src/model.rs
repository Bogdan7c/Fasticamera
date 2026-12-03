//! Модель шума: четыре канала `(S, O)` и ответы «какова дисперсия отсчёта».

use crate::units::{AppliedGain, NoiseField, NoiseVariance, NormalizedSignal, QuadPosition, SampleAveragingFactor};

/// Шум одного канала квадрата 2×2: `σ²(x) = shot·x + read`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelNoise {
    /// Коэффициент `S` — дробовой (фотонный) шум, на единицу сигнала.
    pub shot: f64,
    /// Коэффициент `O` — шум чтения, дисперсия при нулевом сигнале.
    pub read: f64,
}

/// Коэффициент канала нарушает инвариант модели (конечность и неотрицательность).
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error(
    "коэффициент {field:?} канала {position:?} модели шума недопустим: {value} (нужно конечное число не меньше нуля)"
)]
pub struct InvalidChannelNoise {
    /// Позиция канала в квадрате.
    pub position: QuadPosition,
    /// Какой коэффициент.
    pub field: NoiseField,
    /// Отвергнутое значение.
    pub value: f64,
}

/// Модель шума кадра: по одному `(S, O)` на позицию квадрата 2×2.
///
/// Инвариант (проверяет [`NoiseModel::from_channels`]): все коэффициенты конечные и не меньше нуля, поэтому
/// любая дисперсия модели конечна и неотрицательна. Правдоподобие значений (например, `S > 0`) — забота
/// источника модели ([`crate::source`]), а не самой модели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseModel {
    channels: [ChannelNoise; QuadPosition::COUNT],
}

impl NoiseModel {
    /// Модель из четырёх каналов в порядке позиций квадрата.
    pub fn from_channels(channels: [ChannelNoise; QuadPosition::COUNT]) -> Result<Self, InvalidChannelNoise> {
        for (position, channel) in QuadPosition::all().into_iter().zip(channels) {
            for (field, value) in [(NoiseField::Shot, channel.shot), (NoiseField::Read, channel.read)] {
                // Отрицательное и нечисловое отсекаем одним условием: `!(v >= 0)` истинно и для NaN.
                if !value.is_finite() || value < 0.0 {
                    return Err(InvalidChannelNoise { position, field, value });
                }
            }
        }
        Ok(Self { channels })
    }

    /// Модель из каналов, уже проверенных владельцем данных (кривая таблицы проверяет точки при построении,
    /// а интерполяция между допустимыми точками допустимой остаётся).
    pub(crate) const fn from_validated_channels(channels: [ChannelNoise; QuadPosition::COUNT]) -> Self {
        Self { channels }
    }

    /// Шум канала на позиции `position`.
    pub fn channel(&self, position: QuadPosition) -> ChannelNoise {
        self.channels[position.index()]
    }

    /// Дисперсия СЫРОГО отсчёта: `S·max(x, 0) + O`.
    pub fn raw_variance(&self, position: QuadPosition, signal: NormalizedSignal) -> NoiseVariance {
        let channel = self.channel(position);
        NoiseVariance::from_value(channel.shot * signal.photon_signal() + channel.read)
    }

    /// Дисперсия отсчёта ПОСЛЕ усиления `gain`: `g·S·max(y, 0) + g²·O`, где `y = g·x` — усиленный сигнал
    /// (см. вывод в модуль-доке крейта). При единичном усилении совпадает с [`Self::raw_variance`].
    pub fn variance_after_gain(
        &self,
        position: QuadPosition,
        gained_signal: NormalizedSignal,
        gain: AppliedGain,
    ) -> NoiseVariance {
        let channel = self.channel(position);
        let gain = gain.value();
        NoiseVariance::from_value(gain * channel.shot * gained_signal.photon_signal() + gain * gain * channel.read)
    }

    /// Возвращает модель шума после линейного усреднения независимых отсчётов одной фазы CFA
    /// с эффективным коэффициентом `factor = K_eff ≥ 1.0`:
    /// `Var(∑ w_i X_i) = (1 / K_eff) · (S · max(x, 0) + O)`.
    pub fn scaled_for_averaging(&self, factor: SampleAveragingFactor) -> Self {
        let k = factor.value();
        let channels = self.channels.map(|channel| ChannelNoise {
            shot: channel.shot / k,
            read: channel.read / k,
        });
        Self::from_validated_channels(channels)
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
