//! Публичный отчёт о кадре: меры по зонам яркости. Только типы результатов и арифметика над
//! уже накопленными дисперсиями; накопление — в `zone_sums`, обход кадра — в `meter`.

use crate::measurement::{Measurement, Unavailable};
use crate::zones::{ZONE_COUNT, Zone};

/// Остаточный шум канала (яркости или цвета) в зоне: СКО разности «кадр − эталон»
/// с вычитанием шума самого эталона.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResidualNoise {
    /// СКО «до» без поправки на шум эталона.
    pub raw_before_rms: f64,
    /// СКО «после» без поправки на шум эталона.
    pub raw_after_rms: f64,
    /// Сколько вычтено: СКО шума самого эталона (корень из вычтенной дисперсии).
    pub reference_noise_rms: f64,
    /// СКО «до» после вычитания дисперсии эталона (не ниже нуля).
    pub before_rms: f64,
    /// СКО «после» после вычитания дисперсии эталона (не ниже нуля).
    pub after_rms: f64,
    /// Доля «осталось шума» = `after_rms / before_rms`; 1 — шумодав ничего не убрал, 0 — убрал всё.
    pub remaining_share: Measurement<f64>,
}

impl ResidualNoise {
    /// Собирает меру из дисперсий (после вычитания среднего по зоне, сдвиг меряется отдельно).
    pub(crate) fn from_variances(before_variance: f64, after_variance: f64, reference_variance: f64) -> Self {
        // Дисперсия независимых шумов складывается; вычитаем шум эталона, но не уходим ниже нуля:
        // оценка эталона сама случайна, отрицательная дисперсия физического смысла не имеет.
        let before_corrected = (before_variance - reference_variance).max(0.0);
        let after_corrected = (after_variance - reference_variance).max(0.0);
        let before_rms = before_corrected.sqrt();
        let after_rms = after_corrected.sqrt();
        let remaining_share = if before_rms > 0.0 {
            Measurement::Value(after_rms / before_rms)
        } else {
            Measurement::Unavailable(Unavailable::NoNoiseBefore)
        };
        Self {
            raw_before_rms: before_variance.max(0.0).sqrt(),
            raw_after_rms: after_variance.max(0.0).sqrt(),
            reference_noise_rms: reference_variance.max(0.0).sqrt(),
            before_rms,
            after_rms,
            remaining_share,
        }
    }
}

/// Цветные пятна: СКО низкочастотной составляющей цвета (кадр − эталон) на ровных участках.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorBlotches {
    /// Для кадра «до».
    pub before_rms: f64,
    /// Для кадра «после».
    pub after_rms: f64,
    /// Сколько ровных квадратов участвовало в зоне.
    pub flat_quad_count: usize,
}

/// Сдвиг среднего одного канала: среднее (после − эталон) по зоне.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChannelShift {
    /// В линейных долях белого.
    pub absolute: f64,
    /// В долях среднего яркости эталона в зоне (особенно важно для глубоких теней).
    pub relative_to_zone_mean: Measurement<f64>,
}

/// Сдвиг среднего по яркости и двум цветоразностям.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeanShift {
    /// Сдвиг яркости.
    pub luma: ChannelShift,
    /// Сдвиг R − G.
    pub red_minus_green: ChannelShift,
    /// Сдвиг B − G.
    pub blue_minus_green: ChannelShift,
}

/// Все меры одной зоны.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneMeasures {
    /// Число квадратов 2×2 в зоне.
    pub quad_count: usize,
    /// Среднее яркости эталона в зоне.
    pub reference_mean_luma: f64,
    /// Остаточный яркостный шум.
    pub luma_noise: ResidualNoise,
    /// Остаточный цветной шум: среднеквадратичное по R − G и B − G.
    pub color_noise: ResidualNoise,
    /// Сохранение фактуры: 1 — все мелкие детали эталона на месте, 0 — стёрты.
    pub texture_retention: Measurement<f64>,
    /// Доля шума самого эталона в энергии его мелких деталей (0…1): эта часть вычтена из
    /// знаменателя `texture_retention`. Близко к 1 — деталей в зоне почти нет, мера шумит.
    pub reference_texture_noise_share: f64,
    /// Цветные пятна на ровных участках.
    pub color_blotches: Measurement<ColorBlotches>,
    /// Сдвиг среднего (кадр «после»).
    pub mean_shift: MeanShift,
}

/// Отчёт по кадру: исход по каждой зоне яркости.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameMeasures {
    pub(crate) zones: [Measurement<ZoneMeasures>; ZONE_COUNT],
}

impl FrameMeasures {
    /// Меры зоны или явное «нет отсчётов».
    pub fn zone(&self, zone: Zone) -> &Measurement<ZoneMeasures> {
        &self.zones[zone.index()]
    }
}
