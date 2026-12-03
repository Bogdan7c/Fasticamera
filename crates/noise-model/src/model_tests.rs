use super::{ChannelNoise, InvalidChannelNoise, NoiseModel};
use crate::units::{
    AppliedGain, InvalidAveragingFactor, NoiseField, NormalizedSignal, QuadPosition, SampleAveragingFactor,
};

/// Модель с РАЗНЫМИ числами в четырёх каналах: перепутанная позиция сразу меняет ответ.
fn distinct_model() -> NoiseModel {
    NoiseModel::from_channels([
        ChannelNoise {
            shot: 0.004,
            read: 0.000_02,
        },
        ChannelNoise {
            shot: 0.005,
            read: 0.000_03,
        },
        ChannelNoise {
            shot: 0.006,
            read: 0.000_04,
        },
        ChannelNoise {
            shot: 0.007,
            read: 0.000_05,
        },
    ])
    .unwrap()
}

fn signal(value: f64) -> NormalizedSignal {
    NormalizedSignal::new(value).unwrap()
}

fn gain(value: f64) -> AppliedGain {
    AppliedGain::new(value).unwrap()
}

/// Детерминированный генератор равномерных чисел (xorshift64*): тест не зависит от внешних crate-ов
/// и всегда даёт одну и ту же выборку.
struct Uniform(u64);

impl Uniform {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let bits = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
        (bits as f64 + 0.5) / (1u64 << 53) as f64
    }

    /// Стандартное нормальное число (Бокс — Мюллер).
    fn gaussian(&mut self) -> f64 {
        let (u1, u2) = (self.next(), self.next());
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Измеряет среднее и дисперсию `g · raw` по выборке, где `raw = x + N(0, S·x + O)`.
fn measured_gained_variance(channel: ChannelNoise, raw_signal: f64, gain: f64) -> (f64, f64) {
    let mut rng = Uniform(0x9E37_79B9_7F4A_7C15);
    let sigma = (channel.shot * raw_signal + channel.read).sqrt();
    let samples = 400_000;
    let gained: Vec<f64> = (0..samples)
        .map(|_| gain * (raw_signal + sigma * rng.gaussian()))
        .collect();
    let mean = gained.iter().sum::<f64>() / samples as f64;
    let variance = gained.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / (samples - 1) as f64;
    (mean, variance)
}

#[test]
fn quad_position_follows_row_major_parity_of_the_coordinates() {
    let cases = [
        ((0, 0), 0),
        ((1, 0), 1),
        ((0, 1), 2),
        ((1, 1), 3),
        ((2, 3), 2),
        ((3, 2), 1),
        ((5, 7), 3),
        ((4, 4), 0),
    ];
    for ((x, y), expected) in cases {
        assert_eq!(QuadPosition::of_sample(x, y).index(), expected, "({x}, {y})");
    }
}

#[test]
fn variance_in_a_corner_with_gain_matches_the_hand_calculation() {
    let model = distinct_model();
    // Позиция 3 (нечётный x, нечётная y): S = 0,007, O = 0,00005. Усиление угла 4, усиленный сигнал 0,2.
    // Ручной расчёт: g·S·y + g²·O = 4·0,007·0,2 + 16·0,00005 = 0,0056 + 0,0008 = 0,0064.
    let variance = model.variance_after_gain(QuadPosition::of_sample(1, 1), signal(0.2), gain(4.0));
    assert!((variance.value() - 0.0064).abs() < 1e-15, "{}", variance.value());
    assert!((variance.sigma() - 0.08).abs() < 1e-12, "{}", variance.sigma());
}

#[test]
fn negative_signal_leaves_only_the_read_noise() {
    let model = distinct_model();
    let position = QuadPosition::of_sample(0, 1); // S = 0,006, O = 0,00004
    assert_eq!(model.raw_variance(position, signal(-0.03)).value(), 0.000_04);
    // После усиления g = 3 остаётся g²·O = 9·0,00004 — дробового члена нет.
    let after = model.variance_after_gain(position, signal(-0.09), gain(3.0));
    assert!((after.value() - 0.000_36).abs() < 1e-15, "{}", after.value());
}

#[test]
fn raw_variance_uses_the_channel_of_the_position() {
    let model = distinct_model();
    let cases = [((0, 0), 0.004), ((1, 0), 0.005), ((0, 1), 0.006), ((1, 1), 0.007)];
    for ((x, y), shot) in cases {
        let read = model.channel(QuadPosition::of_sample(x, y)).read;
        let variance = model.raw_variance(QuadPosition::of_sample(x, y), signal(0.5)).value();
        assert!((variance - (shot * 0.5 + read)).abs() < 1e-15, "({x}, {y}): {variance}");
    }
}

#[test]
fn from_channels_rejects_negative_and_non_finite_coefficients_naming_the_channel_and_field() {
    let mut channels = [ChannelNoise {
        shot: 0.004,
        read: 0.00002,
    }; 4];
    channels[2].read = -1e-6;
    let error = NoiseModel::from_channels(channels).unwrap_err();
    assert_eq!(
        error,
        InvalidChannelNoise {
            position: QuadPosition::of_sample(0, 1),
            field: NoiseField::Read,
            value: -1e-6
        }
    );
    let mut channels = [ChannelNoise {
        shot: 0.004,
        read: 0.00002,
    }; 4];
    channels[1].shot = f64::NAN;
    let error = NoiseModel::from_channels(channels).unwrap_err();
    assert_eq!(
        (error.position, error.field),
        (QuadPosition::of_sample(1, 0), NoiseField::Shot)
    );
}

#[test]
fn units_reject_invalid_numbers() {
    assert!(NormalizedSignal::new(f64::NAN).is_err());
    assert!(NormalizedSignal::new(f64::INFINITY).is_err());
    assert!(AppliedGain::new(0.0).is_err());
    assert!(AppliedGain::new(-2.0).is_err());
    assert!(AppliedGain::new(f64::NAN).is_err());
    assert_eq!(AppliedGain::new(2.5).unwrap().value(), 2.5);
}

#[test]
fn formula_matches_the_measured_variance_of_amplified_raw_noise() {
    let channel = ChannelNoise {
        shot: 0.004,
        read: 0.000_02,
    };
    let model = NoiseModel::from_channels([channel; 4]).unwrap();
    for (raw_signal, applied) in [(0.05, 1.0), (0.05, 2.5), (0.3, 4.3), (0.6, 1.6)] {
        let (mean, measured) = measured_gained_variance(channel, raw_signal, applied);
        // Формула получает усиленный сигнал y = g·x — среднее выборки.
        let predicted = model
            .variance_after_gain(QuadPosition::of_sample(0, 0), signal(mean), gain(applied))
            .value();
        let relative_error = (measured - predicted).abs() / predicted;
        assert!(
            relative_error < 0.02,
            "x = {raw_signal}, g = {applied}: измерено {measured:e}, формула {predicted:e}, ошибка {relative_error:.4}"
        );
    }
}

#[test]
fn a_naive_raw_model_would_underestimate_the_noise_in_the_corners() {
    let model = NoiseModel::from_channels(
        [ChannelNoise {
            shot: 0.004,
            read: 0.000_02,
        }; 4],
    )
    .unwrap();
    let position = QuadPosition::of_sample(0, 0);
    // Ошибочная модель «шум не зависит от усиления» занижала бы дисперсию на углу с g = 4.
    let with_gain = model.variance_after_gain(position, signal(0.2), gain(4.0)).value();
    let raw_model = model
        .variance_after_gain(position, signal(0.2), AppliedGain::UNITY)
        .value();
    assert!(with_gain > 3.9 * raw_model, "{with_gain:e} против {raw_model:e}");
}

#[test]
fn unit_gain_returns_the_original_noise_model() {
    let model = NoiseModel::from_channels(
        [ChannelNoise {
            shot: 0.002,
            read: 0.00001,
        }; 4],
    )
    .unwrap();
    let position = QuadPosition::of_sample(1, 0);
    let after = model.variance_after_gain(position, signal(0.5), AppliedGain::UNITY);
    assert_eq!(after.value(), 0.002 * 0.5 + 0.00001);
    assert_eq!(after, model.raw_variance(position, signal(0.5)));
}

#[test]
fn averaging_factor_validates_inputs_and_computes_exact_weight_ratio() {
    assert!(SampleAveragingFactor::new(0.99).is_err());
    assert!(SampleAveragingFactor::new(f64::NAN).is_err());
    assert!(SampleAveragingFactor::new(f64::INFINITY).is_err());
    assert_eq!(
        SampleAveragingFactor::from_normalized_weights(&[]),
        Err(InvalidAveragingFactor::EmptyWeights)
    );
    assert_eq!(
        SampleAveragingFactor::from_normalized_weights(&[0.5, -0.1]),
        Err(InvalidAveragingFactor::InvalidWeight { value: -0.1 })
    );
    assert_eq!(
        SampleAveragingFactor::from_normalized_weights(&[0.0, 0.0]),
        Err(InvalidAveragingFactor::NonPositiveWeightSum { sum: 0.0 })
    );

    // 4 равных веса -> K_eff = 4.0.
    let equal_four = SampleAveragingFactor::from_normalized_weights(&[0.25, 0.25, 0.25, 0.25]).unwrap();
    assert!((equal_four.value() - 4.0).abs() < 1e-12);

    // Неравные веса [1, 0.422] -> K_eff = 1.422^2 / (1 + 0.422^2) ≈ 1.716.
    let asymmetric = SampleAveragingFactor::from_normalized_weights(&[1.0, 0.422]).unwrap();
    let expected = (1.422_f64 * 1.422_f64) / (1.0 + 0.422 * 0.422);
    assert!((asymmetric.value() - expected).abs() < 1e-12);

    let combined = equal_four.combine(asymmetric).unwrap();
    assert!((combined.value() - 4.0 * expected).abs() < 1e-12);
}

#[test]
fn scaled_for_averaging_matches_empirical_weighted_variance_with_gain() {
    let model = distinct_model();
    let pos = QuadPosition::of_sample(1, 0);
    let channel = model.channel(pos);
    let raw_signal = 0.25;
    let applied_gain = 3.2;
    let weights = [1.0, 0.422];
    let factor_1d = SampleAveragingFactor::from_normalized_weights(&weights).unwrap();
    let factor_2d = factor_1d.combine(factor_1d).unwrap();
    let scaled_model = model.scaled_for_averaging(factor_2d);

    // Независимые 2×2 отсчёты одной фазы CFA с теми же весами по X и Y, затем усиление угла g = 3.2.
    let norm_w: Vec<f64> = weights.iter().map(|w| w / weights.iter().sum::<f64>()).collect();
    let mut rng = Uniform(0xD1B5_4A32_D192_ED03);
    let sigma = (channel.shot * raw_signal + channel.read).sqrt();
    let trials = 120_000;
    let mut averaged = Vec::with_capacity(trials);
    for _ in 0..trials {
        let mut acc = 0.0;
        for &wy in &norm_w {
            for &wx in &norm_w {
                let sample = raw_signal + sigma * rng.gaussian();
                acc += wx * wy * sample;
            }
        }
        averaged.push(applied_gain * acc);
    }
    let mean = averaged.iter().sum::<f64>() / trials as f64;
    let measured = averaged.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (trials - 1) as f64;

    let predicted = scaled_model
        .variance_after_gain(pos, signal(mean), gain(applied_gain))
        .value();
    let rel_err = (measured - predicted).abs() / predicted;
    assert!(
        rel_err < 0.03,
        "измерено {measured:e}, модель после K_eff {predicted:e}, ошибка {rel_err:.4}"
    );
}
