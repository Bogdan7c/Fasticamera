//! Корзины «сигнал → дисперсия»: пиксели одной позиции квадрата группируются по среднему сигналу
//! (лог-шаг), в корзине копятся суммы, из которых потом считаются средние. Суммы (а не средние) нужны,
//! чтобы корзины разных серий и областей объединялись точно.

use std::collections::BTreeMap;

use noise_model::{NoiseModel, NormalizedSignal, QuadPosition};
use serde::Serialize;

use crate::levels::ChannelLevels;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Номер корзины по уровню сигнала.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BinLevel {
    /// Сигнал ниже потолка тёмной корзины: шум определяется чтением.
    Dark,
    /// Корзина `n` лог-шкалы: сигнал в `[потолок·шаг^n, потолок·шаг^(n+1))`.
    Step(i32),
    /// Одна точка кривой на (серию × область × позицию): средний сигнал и средняя дисперсия ВСЕХ пригодных
    /// пикселей. Внутри набора одной области она единственная; при объединении по группе получает номер.
    Point,
    /// [`BinLevel::Point`] конкретной серии и области внутри группы (номер даёт объединение).
    SeriesPoint(u32),
}

/// Ключ корзины: позиция квадрата и уровень.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BinKey {
    /// Позиция в квадрате 2×2 (`0..4`).
    pub position: u8,
    /// Уровень сигнала.
    pub level: BinLevel,
}

/// Накопленные суммы корзины.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BinSums {
    /// Сколько пикселей в корзине.
    pub pixels: u64,
    /// Сумма степеней свободы оценок дисперсии пикселей (`кадров − 1` на пиксель): определяет точность
    /// средней дисперсии корзины и, значит, вес в подгонке.
    pub degrees_of_freedom: f64,
    /// Сумма нормированных средних сигналов.
    pub sum_signal: f64,
    /// Сумма измеренных дисперсий (нормированных единиц).
    pub sum_variance: f64,
    /// Пикселей, у которых есть предсказание профиля телефона.
    pub profile_pixels: u64,
    /// Сумма измеренных дисперсий ТОЛЬКО тех пикселей, у которых есть профиль.
    pub profile_measured_sum: f64,
    /// Сумма дисперсий профиля телефона в тех же пикселях.
    pub profile_predicted_sum: f64,
}

impl BinSums {
    /// Складывает суммы другой корзины с тем же ключом.
    pub fn absorb(&mut self, other: &Self) {
        self.pixels += other.pixels;
        self.degrees_of_freedom += other.degrees_of_freedom;
        self.sum_signal += other.sum_signal;
        self.sum_variance += other.sum_variance;
        self.profile_pixels += other.profile_pixels;
        self.profile_measured_sum += other.profile_measured_sum;
        self.profile_predicted_sum += other.profile_predicted_sum;
    }

    /// Средний сигнал корзины (нормированный).
    pub fn mean_signal(&self) -> f64 {
        self.sum_signal / self.pixels as f64
    }

    /// Средняя измеренная дисперсия корзины (нормированные единицы).
    pub fn mean_variance(&self) -> f64 {
        self.sum_variance / self.pixels as f64
    }
}

/// Набор корзин области/серии/группы.
#[derive(Debug, Clone, Default)]
pub struct BinSet {
    bins: BTreeMap<BinKey, BinSums>,
}

impl BinSet {
    /// Объединяет другой набор в этот (корзины с одним ключом складываются).
    pub fn absorb(&mut self, other: &Self) {
        for (key, sums) in &other.bins {
            self.bins.entry(*key).or_default().absorb(sums);
        }
    }

    /// Корзины по возрастанию ключа.
    pub fn iter(&self) -> impl Iterator<Item = (&BinKey, &BinSums)> {
        self.bins.iter()
    }

    /// Корзины одной позиции.
    pub fn of_position(&self, position: QuadPosition) -> impl Iterator<Item = (&BinKey, &BinSums)> {
        let index = position.index() as u8;
        self.bins.iter().filter(move |(key, _)| key.position == index)
    }

    /// Точки со средним сигналом ниже потолка тёмной корзины становятся тёмными точками.
    fn relabel_dark_points(&mut self, settings: &AnalysisSettings) {
        let keys: Vec<BinKey> = self
            .bins
            .iter()
            .filter(|(key, sums)| key.level == BinLevel::Point && sums.mean_signal() < settings.dark_bin_ceiling)
            .map(|(key, _)| *key)
            .collect();
        for key in keys {
            if let Some(sums) = self.bins.remove(&key) {
                self.bins
                    .entry(BinKey {
                        position: key.position,
                        level: BinLevel::Dark,
                    })
                    .or_default()
                    .absorb(&sums);
            }
        }
    }

    /// Объединяет другой набор, присваивая его точкам [`BinLevel::Point`] номер `ordinal` (точки разных серий и
    /// областей в группе не склеиваются, как склеиваются корзины по сигналу).
    pub fn absorb_numbering_points(&mut self, other: &Self, ordinal: u32) {
        for (key, sums) in &other.bins {
            let level = match key.level {
                BinLevel::Point => BinLevel::SeriesPoint(ordinal),
                other_level => other_level,
            };
            self.bins
                .entry(BinKey {
                    position: key.position,
                    level,
                })
                .or_default()
                .absorb(sums);
        }
    }

    /// Есть ли хоть одна корзина.
    pub fn is_empty(&self) -> bool {
        self.bins.is_empty()
    }

    /// Кладёт готовую корзину под ключ (для тестов потребителей наборов: у набора нет иного способа задать суммы).
    #[cfg(test)]
    pub(crate) fn absorb_single_for_test(&mut self, key: BinKey, sums: BinSums) {
        self.bins.entry(key).or_default().absorb(&sums);
    }

    fn add_pixel(&mut self, key: BinKey, pixel: PixelContribution) {
        let sums = self.bins.entry(key).or_default();
        sums.pixels += 1;
        sums.degrees_of_freedom += pixel.degrees_of_freedom;
        sums.sum_signal += pixel.signal;
        sums.sum_variance += pixel.measured_variance;
        if let Some(predicted) = pixel.profile_variance {
            sums.profile_pixels += 1;
            sums.profile_measured_sum += pixel.measured_variance;
            sums.profile_predicted_sum += predicted;
        }
    }
}

/// Вклад одного пикселя в корзину.
#[derive(Debug, Clone, Copy)]
struct PixelContribution {
    signal: f64,
    measured_variance: f64,
    degrees_of_freedom: f64,
    profile_variance: Option<f64>,
}

/// Номер корзины по сигналу.
pub fn level_of_signal(signal: f64, settings: &AnalysisSettings) -> BinLevel {
    if signal < settings.dark_bin_ceiling {
        return BinLevel::Dark;
    }
    let steps = (signal / settings.dark_bin_ceiling).ln() / settings.bin_log_step.ln();
    BinLevel::Step(steps.floor() as i32)
}

/// Границы корзины по уровню (для таблицы отчёта): `[нижняя, верхняя)` в нормированном сигнале.
pub fn level_bounds(level: BinLevel, settings: &AnalysisSettings) -> (f64, f64) {
    match level {
        BinLevel::Dark => (f64::NEG_INFINITY, settings.dark_bin_ceiling),
        // У точки серии нет границ сигнала: это среднее всех её пикселей.
        BinLevel::Point | BinLevel::SeriesPoint(_) => (f64::NAN, f64::NAN),
        BinLevel::Step(step) => (
            settings.dark_bin_ceiling * settings.bin_log_step.powi(step),
            settings.dark_bin_ceiling * settings.bin_log_step.powi(step + 1),
        ),
    }
}

/// Как пиксели области раскладываются по корзинам.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinningMode {
    /// По среднему сигналу пикселя (лог-шаг): ровное поле, где сигнал растёт от пикселя к пикселю.
    BySignal,
    /// Одна «тёмная точка»: у закрытого объектива настоящий сигнал у всех пикселей один (≈ 0), а различие
    /// средних — неподвижный узор и тёмный ток. Корзины x > 0 там — «подогретые» пиксели, а не точки кривой
    /// шума, поэтому нормальные пиксели позиции идут все вместе в одну тёмную корзину (вес — по числу
    /// пикселей и степеней свободы). Хвост описывается отдельно ([`crate::dark::measure_dark_tail`]).
    SingleDarkPoint,
    /// Одна точка на (серию × область × позицию): средний сигнал и средняя временная дисперсия всех пригодных
    /// пикселей. Для линейной модели `E[σ²] = S·E[x] + O` это точно при любом разбросе `x` внутри области.
    /// Раскладка по ВЫБОРОЧНОМУ среднему пикселя (см. [`BinningMode::BySignal`]) смещает края: в хвостах средних
    /// обогащены пиксели с большей собственной дисперсией (выбор по той же выборке), поэтому в подгонку и в
    /// ворота идут только такие точки, а корзины по сигналу остаются диагностикой. Точка со средним сигналом
    /// ниже `dark_bin_ceiling` — это тёмная точка ([`BinLevel::Dark`]).
    SeriesPoint,
}

/// Пиксель области перед раскладкой: что о нём известно из статистики.
#[derive(Debug, Clone, Copy)]
pub struct PixelView {
    /// Линейный индекс пикселя в области.
    pub index: usize,
    /// Позиция пикселя в квадрате 2×2.
    pub position: QuadPosition,
    /// Нормированный средний сигнал.
    pub signal: f64,
    /// Измеренная дисперсия (нормированные единицы).
    pub variance: f64,
}

/// Как пиксель попадает в корзину: сигнал, по которому он раскладывается, и дисперсия, которую копим.
#[derive(Debug, Clone, Copy)]
pub struct BinnedPixel {
    /// Сигнал для выбора корзины (например, усиленный виньетированием).
    pub signal: f64,
    /// Измеренная дисперсия в тех же единицах, что сигнал.
    pub variance: f64,
    /// Дисперсия профиля для этого пикселя, если профиль есть.
    pub profile_variance: Option<f64>,
}

/// Раскладывает пиксели области по корзинам; `transform` решает, как пиксель входит в корзину
/// (`None` — пиксель пропущен); `excluded_pixels` — карта дефектных пикселей (`true` — не брать). Пиксель с отсчётами в белом или со средним выше доли
/// `saturation_fraction` диапазона до `transform` не доходит (дисперсия обрезана белым и занижена).
pub fn bin_region_with(
    stats: &TemporalStats,
    levels: &ChannelLevels,
    settings: &AnalysisSettings,
    mode: BinningMode,
    excluded_pixels: Option<&[bool]>,
    mut transform: impl FnMut(PixelView) -> Option<BinnedPixel>,
) -> BinSet {
    let mut set = BinSet::default();
    let width = stats.geometry.width as usize;
    let degrees_of_freedom = f64::from(stats.frame_count.saturating_sub(1));
    for (index, (&mean_dn, &variance_dn2)) in stats.mean.iter().zip(&stats.variance).enumerate() {
        if stats.saturated_samples[index] > 0 {
            continue;
        }
        if excluded_pixels.is_some_and(|flags| flags[index]) {
            continue;
        }
        let position = stats
            .geometry
            .position_of((index % width) as u32, (index / width) as u32);
        let signal = levels.normalize(position, mean_dn);
        if signal > settings.saturation_fraction {
            continue;
        }
        let view = PixelView {
            index,
            position,
            signal,
            variance: levels.variance_to_normalized(position, variance_dn2),
        };
        let Some(binned) = transform(view) else { continue };
        set.add_pixel(
            BinKey {
                position: position.index() as u8,
                level: match mode {
                    BinningMode::BySignal => level_of_signal(binned.signal, settings),
                    BinningMode::SingleDarkPoint => BinLevel::Dark,
                    BinningMode::SeriesPoint => BinLevel::Point,
                },
            },
            PixelContribution {
                signal: binned.signal,
                measured_variance: binned.variance,
                degrees_of_freedom,
                profile_variance: binned.profile_variance,
            },
        );
    }
    if mode == BinningMode::SeriesPoint {
        set.relabel_dark_points(settings);
    }
    set
}

/// Корзины СЫРЫХ отсчётов: профиль телефона предсказывает дисперсию от сигнала пикселя как есть.
pub fn bin_region(
    stats: &TemporalStats,
    levels: &ChannelLevels,
    settings: &AnalysisSettings,
    phone_model: Option<&NoiseModel>,
    mode: BinningMode,
    excluded_pixels: Option<&[bool]>,
) -> BinSet {
    bin_region_with(stats, levels, settings, mode, excluded_pixels, |pixel| {
        let profile_variance = phone_model.and_then(|model| {
            NormalizedSignal::new(pixel.signal)
                .ok()
                .map(|normalized| model.raw_variance(pixel.position, normalized).value())
        });
        Some(BinnedPixel {
            signal: pixel.signal,
            variance: pixel.variance,
            profile_variance,
        })
    })
}

#[cfg(test)]
#[path = "binning_tests.rs"]
mod tests;
