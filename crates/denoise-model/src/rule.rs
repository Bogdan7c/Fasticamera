//! Шов «правило сложения отсчёта»: что кандидат временного слоя видит об одном отсчёте и что
//! возвращает. Рамка ([`crate::driver`]) готовит всё общее — перенос памяти, пересчёт экспозиции,
//! соседей, дисперсию по модели шума, признак обрезки; кандидат решает только, как сложить.
//!
//! Контекст рассчитан на обоих кандидатов сессии 05:
//! * «проверка по модели шума» сравнивает `history.value − current` с дисперсией
//!   ([`SampleContext::noise_variance_at`]) текущего отсчёта и истории (`σ²(история) / count`);
//! * «зажим к окрестности» ограничивает историю разбросом [`SameColourNeighbourhood`].
//!
//! Все значения — в единицах плоскости ТЕКУЩЕГО кадра: история уже переведена из линейных
//! единиц памяти (`m · g · r`). Отрицательные значения приходят и уходят как есть (инвариант 1).

use noise_model::{AppliedGain, InvalidSignal, NoiseVariance, QuadPosition};

use crate::clip::{SampleClip, SensorSaturation};
use crate::exposure::ExposureRatio;
use crate::ledger::FoldAlignment;
use crate::noise_thresholds::SampleNoise;
use crate::params::AccumulationLimit;
use crate::plane::MosaicColour;

/// Шаг по подсетке своего цвета (2 пикселя плоскости).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeighbourStep {
    /// На узел назад (−2 пикселя).
    Before,
    /// Тот же узел.
    Same,
    /// На узел вперёд (+2 пикселя).
    After,
}

impl NeighbourStep {
    const ALL: [Self; 3] = [Self::Before, Self::Same, Self::After];

    fn slot(self) -> usize {
        match self {
            Self::Before => 0,
            Self::Same => 1,
            Self::After => 2,
        }
    }

    /// Смещение в пикселях плоскости.
    pub(crate) fn plane_offset(self) -> i64 {
        match self {
            Self::Before => -2,
            Self::Same => 0,
            Self::After => 2,
        }
    }
}

/// Соседи 3×3 по подсетке своего цвета ТЕКУЩЕГО кадра. У края кадра соседа за краем нет
/// (`None`), его не подменяют повтором: кандидат сам решает, хватает ли ему оставшихся.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SameColourNeighbourhood {
    /// `[строка][столбец]`, центр `[1][1]` — сам отсчёт.
    samples: [[Option<f32>; 3]; 3],
}

impl SameColourNeighbourhood {
    /// Соседи по функции «сдвиг по столбцу, сдвиг по строке → значение» (рамка; руками — в тестах правил).
    pub fn from_lookup(lookup: impl Fn(NeighbourStep, NeighbourStep) -> Option<f32>) -> Self {
        let mut samples = [[None; 3]; 3];
        for row in NeighbourStep::ALL {
            for column in NeighbourStep::ALL {
                samples[row.slot()][column.slot()] = lookup(column, row);
            }
        }
        Self { samples }
    }

    /// Сосед со сдвигом `horizontal`, `vertical` по подсетке; `None` — за краем кадра.
    pub fn at(&self, horizontal: NeighbourStep, vertical: NeighbourStep) -> Option<f32> {
        self.samples[vertical.slot()][horizontal.slot()]
    }

    /// Все имеющиеся соседи, включая сам отсчёт (от 4 в углу до 9).
    pub fn available(&self) -> impl Iterator<Item = f32> + '_ {
        self.samples.iter().flatten().filter_map(|sample| *sample)
    }
}

/// Перенесённая история отсчёта.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WarpedHistory {
    /// Значение памяти в единицах плоскости текущего кадра: `m · g · r` (см. [`crate::exposure`]).
    pub value: f32,
    /// Сколько кадров в памяти здесь (≥ 1).
    pub count: f32,
    /// Значение относительно обрезки плоскости текущего кадра.
    pub clip: SampleClip,
    /// Насыщение: память помечена насыщенной при записи (обрезанная память, пересчитанная к более
    /// короткой экспозиции, остаётся насыщенной) или её линейный сигнал при текущей экспозиции
    /// `m · r` дошёл до порога.
    pub saturation: SensorSaturation,
}

/// Что кандидат видит об одном отсчёте.
///
/// Поля открыты: рамка собирает контекст сама, а кандидат может собрать его руками в тестах
/// своего правила (модель шума — [`SampleNoise`] из `NoiseThresholds::from_outcome`, позиция —
/// `PlaneGeometry::quad_position`). Согласованность полей — забота того, кто собирает.
#[derive(Debug, Clone, Copy)]
pub struct SampleContext<'a> {
    /// Координаты отсчёта в плоскости.
    pub x: u32,
    pub y: u32,
    /// Цвет отсчёта.
    pub colour: MosaicColour,
    /// Позиция отсчёта в квадрате 2×2 БУФЕРА (канал модели шума).
    pub quad: QuadPosition,
    /// Значение текущего кадра.
    pub current: f32,
    /// Усиление отсчёта `g` (виньетирование × баланс текущего кадра): линейный сигнал — `current / g`.
    pub gain: AppliedGain,
    /// Текущее значение относительно обрезки плоскости.
    pub current_clip: SampleClip,
    /// Насыщение сенсора у текущего отсчёта (`current / g` против порога).
    pub current_saturation: SensorSaturation,
    /// Соседи своего цвета в текущем кадре.
    pub neighbours: SameColourNeighbourhood,
    /// История; `None` — памяти здесь нет (вне кадра памяти, за горизонтом переноса, узел без памяти).
    pub history: Option<WarpedHistory>,
    /// Текущая экспозиция / опорная экспозиция памяти (история уже пересчитана; для сведения).
    pub exposure_ratio: ExposureRatio,
    /// Как память совмещена (допущение неподвижности или ответ модуля движения с ошибкой).
    pub alignment: FoldAlignment,
    /// Предел накопления: возвращаемое число кадров не больше него.
    pub limit: AccumulationLimit,
    /// Модель шума текущего кадра.
    pub noise: &'a SampleNoise,
}

/// Дисперсия шума в единицах плоскости текущего кадра в квадрате.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct PlaneVariance(f64);

impl PlaneVariance {
    /// Дисперсия `σ²`.
    pub const fn value(self) -> f64 {
        self.0
    }

    /// Стандартное отклонение `σ`.
    pub fn sigma(self) -> f64 {
        self.0.sqrt()
    }
}

impl SampleContext<'_> {
    /// Дисперсия шума одного кадра в этом отсчёте при значении `plane_value`: модель шума
    /// текущего кадра, канал квадрата и усиление — этого отсчёта. Значение выбирает кандидат: по
    /// текущему (шумное) или по истории (точнее, когда история надёжна).
    pub fn noise_variance_at(&self, plane_value: f32) -> Result<PlaneVariance, InvalidSignal> {
        let variance: NoiseVariance = self.noise.variance_in_plane(self.quad, plane_value, self.gain)?;
        Ok(PlaneVariance(variance.value()))
    }

    /// Приближённая дисперсия шума истории: `σ²(история) / count` — дисперсия одного кадра по
    /// модели ТЕКУЩЕГО кадра при значении истории, делённая на число сложившихся кадров. `None` —
    /// истории нет.
    ///
    /// Ограничение (записано, не скрыто): это шум так, будто все кадры памяти сняты с текущим ISO.
    /// Смена выдержки и смена ISO по-разному меняют дробовой член и шум чтения в единицах
    /// плоскости; точная дисперсия истории требует моделей кадров памяти, которых у рамки нет.
    pub fn history_noise_variance(&self) -> Result<Option<PlaneVariance>, InvalidSignal> {
        let Some(history) = self.history else {
            return Ok(None);
        };
        let single_frame = self.noise_variance_at(history.value)?;
        Ok(Some(PlaneVariance(single_frame.value() / f64::from(history.count))))
    }
}

/// Итог сложения отсчёта.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FoldedSample {
    /// Значение выхода в единицах текущего кадра (конечное, знак любой).
    pub value: f32,
    /// Сколько кадров теперь сложилось здесь: `1 ≤ count ≤ предел`.
    pub count: f32,
}

/// Правило сложения отсчёта — его реализуют кандидаты временного слоя.
pub trait TemporalRule {
    /// Ошибка кандидата (например, нечисловой сигнал при запросе дисперсии).
    type Error: std::error::Error + 'static;

    /// Сложить отсчёт. Зовётся для каждого отсчёта сложения, в том числе без истории
    /// (`history = None`): что делать там (обычно «только текущий кадр, count = 1»), решает правило.
    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, Self::Error>;
}
