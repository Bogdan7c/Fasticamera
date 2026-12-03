//! Пороги шума кадра для временного слоя: модель шума кадра или различимая причина, почему её нет.
//!
//! Слой не выдумывает порог (инвариант 4: пороги — от модели шума): без модели кадр не
//! складывается с памятью ([`crate::ledger`]), а не складывается «с порогом по умолчанию».

use noise_model::{
    AppliedGain, NoModelReason, NoiseModel, NoiseModelOutcome, NoiseVariance, NormalizedSignal, QuadPosition,
    SampleAveragingFactor,
};

/// Пороги шума кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoiseThresholds {
    /// Модель есть.
    Ready(SampleNoise),
    /// Модели нет; причина источника модели сохранена как есть.
    Unavailable(NoModelReason),
}

impl NoiseThresholds {
    /// Пороги из исхода источника модели шума (`NoiseModelSource::resolve`). Происхождение модели
    /// временному слою не нужно: профиль телефона и таблица устройства для него одинаковы (DN39).
    pub fn from_outcome(outcome: NoiseModelOutcome) -> Self {
        match outcome {
            NoiseModelOutcome::Ready { model, .. } => Self::Ready(SampleNoise { model }),
            NoiseModelOutcome::Unavailable(reason) => Self::Unavailable(reason),
        }
    }

    /// Масштабирует модель шума на коэффициент усреднения отсчётов сетки превью (`K_eff ≥ 1`).
    /// Состояние `Unavailable` не подменяется и сохраняет исходную причину.
    pub fn scaled_for_averaging(&self, factor: SampleAveragingFactor) -> Self {
        match self {
            Self::Ready(noise) => Self::Ready(noise.scaled_for_averaging(factor)),
            Self::Unavailable(reason) => Self::Unavailable(*reason),
        }
    }
}

/// Шум отсчёта плоскости по модели кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampleNoise {
    model: NoiseModel,
}

/// Коэффициенты одного канала квадрата для шейдера: `σ²(x) = shot·x + read` в нормированных
/// единицах «чёрный → белый», в `f32`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShaderChannelNoise {
    pub shot: f32,
    pub read: f32,
}

impl SampleNoise {
    /// Дисперсия отсчёта плоскости со значением `plane_value` и усилением отсчёта `gain`
    /// (виньетирование × баланс), в единицах плоскости в квадрате. Формула — у модели шума
    /// (`variance_after_gain`: `g·S·max(y, 0) + g²·O`), здесь не повторяется.
    ///
    /// `position` — позиция отсчёта в квадрате 2×2 БУФЕРА (`PlaneGeometry::quad_position`).
    /// Нечисловое значение — ошибка вызывающего, а не нулевая дисперсия.
    pub fn variance_in_plane(
        &self,
        position: QuadPosition,
        plane_value: f32,
        gain: AppliedGain,
    ) -> Result<NoiseVariance, noise_model::InvalidSignal> {
        let signal = NormalizedSignal::new(f64::from(plane_value))?;
        Ok(self.model.variance_after_gain(position, signal, gain))
    }

    /// Коэффициенты по позициям квадрата буфера в `f32` — для параметров шейдера GPU-crate-а.
    /// Сужение `f64 → f32` теряет ≈ 1e-7 относительной точности: для порога это ничто.
    pub fn shader_coefficients(&self) -> [ShaderChannelNoise; QuadPosition::COUNT] {
        QuadPosition::all().map(|position| {
            let channel = self.model.channel(position);
            ShaderChannelNoise {
                shot: channel.shot as f32,
                read: channel.read as f32,
            }
        })
    }

    /// Возвращает модель шума после линейного усреднения `factor = K_eff` независимых отсчётов.
    pub fn scaled_for_averaging(&self, factor: SampleAveragingFactor) -> Self {
        Self {
            model: self.model.scaled_for_averaging(factor),
        }
    }
}

#[cfg(test)]
mod tests {
    use noise_model::{ChannelNoise, NoiseModelProvenance};

    use super::*;

    fn model() -> NoiseModel {
        NoiseModel::from_channels([
            ChannelNoise { shot: 4e-3, read: 1e-5 },
            ChannelNoise { shot: 5e-3, read: 2e-5 },
            ChannelNoise { shot: 6e-3, read: 3e-5 },
            ChannelNoise { shot: 7e-3, read: 4e-5 },
        ])
        .unwrap()
    }

    fn ready() -> SampleNoise {
        let outcome = NoiseModelOutcome::Ready {
            model: model(),
            provenance: NoiseModelProvenance::PhoneProfile,
        };
        match NoiseThresholds::from_outcome(outcome) {
            NoiseThresholds::Ready(noise) => noise,
            NoiseThresholds::Unavailable(reason) => panic!("модель была: {reason:?}"),
        }
    }

    #[test]
    fn ready_variance_is_the_model_variance_after_gain() {
        let noise = ready();
        let gain = AppliedGain::new(1.75).unwrap();
        for position in QuadPosition::all() {
            for value in [-0.02f32, 0.0, 0.3, 0.9] {
                let expected =
                    model().variance_after_gain(position, NormalizedSignal::new(f64::from(value)).unwrap(), gain);
                assert_eq!(noise.variance_in_plane(position, value, gain), Ok(expected));
            }
        }
        // Разные позиции — разные каналы: иначе пороги перепутали бы цвета.
        let first = noise.variance_in_plane(QuadPosition::all()[0], 0.5, gain).unwrap();
        let last = noise.variance_in_plane(QuadPosition::all()[3], 0.5, gain).unwrap();
        assert!(last.value() > first.value());
    }

    #[test]
    fn non_finite_value_is_an_error_not_a_variance() {
        assert!(
            ready()
                .variance_in_plane(QuadPosition::all()[0], f32::NAN, AppliedGain::UNITY)
                .is_err()
        );
    }

    #[test]
    fn shader_coefficients_reproduce_the_model_within_f32() {
        let noise = ready();
        let gain = 2.5f32;
        for (position, channel) in QuadPosition::all().into_iter().zip(noise.shader_coefficients()) {
            for value in [-0.1f32, 0.0, 0.01, 0.5, 1.0] {
                // Формула шейдера (двойник GLSL): g·S·max(y, 0) + g²·O в f32.
                let shader = gain * channel.shot * value.max(0.0) + gain * gain * channel.read;
                let model = noise
                    .variance_in_plane(position, value, AppliedGain::new(f64::from(gain)).unwrap())
                    .unwrap()
                    .value();
                assert!(
                    ((f64::from(shader) - model) / model).abs() < 1e-6,
                    "{position:?} {value}"
                );
            }
        }
    }

    #[test]
    fn unavailable_keeps_the_source_reason() {
        let reason = NoModelReason::IsoOutsideTable { min: 100, max: 3200 };
        assert_eq!(
            NoiseThresholds::from_outcome(NoiseModelOutcome::Unavailable(reason)),
            NoiseThresholds::Unavailable(reason)
        );
    }
}
