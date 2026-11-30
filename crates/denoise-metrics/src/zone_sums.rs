//! Накопители сумм по зоне: пока мы обходим кадр, в каждую зону складываются моменты разностей.
//! В конце `finish` превращает суммы в отчёт. Суммы — `f64`: миллионы слагаемых.

use crate::measurement::{Measurement, Unavailable};
use crate::measures::{ChannelShift, ColorBlotches, MeanShift, ResidualNoise, ZoneMeasures};
use crate::settings::MeasureSettings;

/// Индексы каналов в массивах моментов.
pub(crate) const LUMA: usize = 0;
pub(crate) const RED_MINUS_GREEN: usize = 1;
pub(crate) const BLUE_MINUS_GREEN: usize = 2;

/// Первые два момента: счёт, сумма, сумма квадратов.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moments {
    count: usize,
    sum: f64,
    sum_squares: f64,
}

impl Moments {
    pub(crate) fn push(&mut self, value: f32) {
        let value = f64::from(value);
        self.count += 1;
        self.sum += value;
        self.sum_squares += value * value;
    }

    fn mean(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }

    /// Дисперсия вокруг собственного среднего (сдвиг в неё не входит — он мерится отдельно).
    fn variance(&self) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let count = self.count as f64;
        (self.sum_squares / count - (self.sum / count).powi(2)).max(0.0)
    }
}

/// Что известно про мелкие детали эталона в зоне (не зависит от проверяемого кадра).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ZoneTexture {
    /// Σ hp(эталон)² за вычетом ожидаемой энергии шума эталона: энергия «настоящих» деталей.
    pub(crate) signal_energy: f64,
    /// Доля шума в Σ hp(эталон)² (0…1): сколько вычли.
    pub(crate) noise_share: f64,
}

/// Суммы одной зоны.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ZoneSums {
    pub(crate) quad_count: usize,
    /// Сумма яркости эталона по зоне.
    pub(crate) reference_luma_sum: f64,
    /// Сумма дисперсий среднего эталона: яркость.
    pub(crate) reference_luma_variance_sum: f64,
    /// Сумма дисперсий среднего эталона: цвет (среднее по R − G и B − G).
    pub(crate) reference_color_variance_sum: f64,
    /// Разности «кадр до − эталон» по каналам (яркость, R − G, B − G).
    pub(crate) before: [Moments; 3],
    /// Разности «кадр после − эталон» по каналам.
    pub(crate) after: [Moments; 3],
    /// Σ hp(после)·hp(эталон) по зоне.
    pub(crate) texture_cross_sum: f64,
    /// Низкочастотная часть цветоразностей (до) на ровных квадратах: R − G, B − G.
    pub(crate) blotch_before: [Moments; 2],
    /// То же для кадра «после».
    pub(crate) blotch_after: [Moments; 2],
}

impl ZoneSums {
    /// Превращает суммы в отчёт. `texture` — свойства мелких деталей эталона в этой зоне.
    pub(crate) fn finish(&self, texture: ZoneTexture, settings: &MeasureSettings) -> Measurement<ZoneMeasures> {
        if self.quad_count == 0 {
            return Measurement::Unavailable(Unavailable::NoSamples);
        }
        let quad_count = self.quad_count as f64;
        let reference_mean_luma = self.reference_luma_sum / quad_count;
        Measurement::Value(ZoneMeasures {
            quad_count: self.quad_count,
            reference_mean_luma,
            luma_noise: ResidualNoise::from_variances(
                self.before[LUMA].variance(),
                self.after[LUMA].variance(),
                self.reference_luma_variance_sum / quad_count,
            ),
            color_noise: ResidualNoise::from_variances(
                Self::mean_variance(&self.before[RED_MINUS_GREEN..=BLUE_MINUS_GREEN]),
                Self::mean_variance(&self.after[RED_MINUS_GREEN..=BLUE_MINUS_GREEN]),
                self.reference_color_variance_sum / quad_count,
            ),
            texture_retention: self.texture_retention(texture.signal_energy),
            reference_texture_noise_share: texture.noise_share,
            color_blotches: self.color_blotches(),
            mean_shift: self.mean_shift(reference_mean_luma, settings),
        })
    }

    /// Среднее по каналам дисперсий моментов.
    fn mean_variance(channels: &[Moments]) -> f64 {
        channels.iter().map(Moments::variance).sum::<f64>() / channels.len() as f64
    }

    /// retention = Σ hp(после)·hp(эталон) / Σ hp(эталон)². Шум «после», не связанный с эталоном,
    /// в среднем даёт нулевой вклад в числитель. Шум самого эталона сидит в знаменателе и без
    /// поправки занижал бы результат (необработанный кадр давал бы ~0,95, а не 1), поэтому из
    /// знаменателя вычтена ожидаемая энергия этого шума (`ZoneTexture::signal_energy`).
    fn texture_retention(&self, texture_reference_energy: f64) -> Measurement<f64> {
        if texture_reference_energy > 0.0 {
            Measurement::Value(self.texture_cross_sum / texture_reference_energy)
        } else {
            Measurement::Unavailable(Unavailable::NoReferenceTexture)
        }
    }

    fn color_blotches(&self) -> Measurement<ColorBlotches> {
        let flat_quad_count = self.blotch_after[0].count;
        if flat_quad_count == 0 {
            return Measurement::Unavailable(Unavailable::NoFlatAreas);
        }
        Measurement::Value(ColorBlotches {
            before_rms: Self::mean_variance(&self.blotch_before).sqrt(),
            after_rms: Self::mean_variance(&self.blotch_after).sqrt(),
            flat_quad_count,
        })
    }

    fn mean_shift(&self, reference_mean_luma: f64, settings: &MeasureSettings) -> MeanShift {
        let relative_available = reference_mean_luma.abs() >= settings.min_zone_mean_for_relative;
        let channel_shift = |moments: &Moments| {
            let absolute = moments.mean();
            ChannelShift {
                absolute,
                relative_to_zone_mean: if relative_available {
                    Measurement::Value(absolute / reference_mean_luma)
                } else {
                    Measurement::Unavailable(Unavailable::ReferenceMeanNearZero)
                },
            }
        };
        MeanShift {
            luma: channel_shift(&self.after[LUMA]),
            red_minus_green: channel_shift(&self.after[RED_MINUS_GREEN]),
            blue_minus_green: channel_shift(&self.after[BLUE_MINUS_GREEN]),
        }
    }
}
