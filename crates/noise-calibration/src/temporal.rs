//! Временная статистика пикселей: среднее и несмещённая дисперсия по кадрам для каждого отсчёта области.
//!
//! Накопление — алгоритм Уэлфорда в `f64` (не теряет точность на больших средних и малых дисперсиях,
//! в отличие от «сумма и сумма квадратов»). Две половины серии копятся раздельно и склеиваются формулой
//! Чана: одна и та же работа даёт и оценку по всем кадрам, и оценки по первой/второй половине
//! (повторяемость).

use crate::geometry::PlaneGeometry;

/// Поправка кадра перед накоплением: сигнал над чёрным делится на относительную яркость строки
/// (см. [`crate::flicker`]).
#[derive(Debug, Clone, Copy)]
pub struct FrameCorrection<'a> {
    /// Чёрный по позициям квадрата (DN): поправка трогает только сигнал над чёрным.
    pub black: [f64; 4],
    /// Множитель сигнала для каждой строки области (`1 / (1 + φ)`).
    pub row_scale: &'a [f64],
}

/// Накопитель временной статистики области.
#[derive(Debug, Clone)]
pub struct PixelAccumulator {
    geometry: PlaneGeometry,
    count: u32,
    mean: Vec<f64>,
    sum_squared_deviations: Vec<f64>,
    saturated_samples: Vec<u32>,
}

/// Готовая временная статистика области.
#[derive(Debug, Clone)]
pub struct TemporalStats {
    /// Геометрия области.
    pub geometry: PlaneGeometry,
    /// Сколько кадров вошло.
    pub frame_count: u32,
    /// Среднее по кадрам, DN.
    pub mean: Vec<f64>,
    /// Несмещённая дисперсия по кадрам, DN² (0, если кадров меньше двух).
    pub variance: Vec<f64>,
    /// Сколько отсчётов пикселя упёрлось в белый уровень.
    pub saturated_samples: Vec<u32>,
}

impl PixelAccumulator {
    /// Пустой накопитель области.
    pub fn new(geometry: PlaneGeometry) -> Self {
        let samples = geometry.sample_count();
        Self {
            geometry,
            count: 0,
            mean: vec![0.0; samples],
            sum_squared_deviations: vec![0.0; samples],
            saturated_samples: vec![0; samples],
        }
    }

    /// Добавляет кадр. Отсчёт `>= white_level` считается упёршимся в белый (по СЫРОМУ значению).
    pub fn push_frame(&mut self, frame: &[u16], white_level: u16, correction: Option<FrameCorrection<'_>>) {
        debug_assert_eq!(frame.len(), self.mean.len());
        self.count += 1;
        let count = f64::from(self.count);
        let width = self.geometry.width as usize;
        for (index, &raw) in frame.iter().enumerate() {
            if raw >= white_level {
                self.saturated_samples[index] += 1;
            }
            let value = match correction {
                None => f64::from(raw),
                Some(correction) => {
                    let (x, y) = (index % width, index / width);
                    let position = self.geometry.position_of(x as u32, y as u32);
                    let black = correction.black[position.index()];
                    black + (f64::from(raw) - black) * correction.row_scale[y]
                }
            };
            let delta = value - self.mean[index];
            self.mean[index] += delta / count;
            self.sum_squared_deviations[index] += delta * (value - self.mean[index]);
        }
    }

    /// Сколько кадров накоплено.
    pub fn frame_count(&self) -> u32 {
        self.count
    }

    /// Накопитель, объединяющий два непересекающихся набора кадров (формула Чана).
    pub fn merged(&self, other: &Self) -> Self {
        debug_assert_eq!(self.geometry, other.geometry);
        let total = self.count + other.count;
        let (count_a, count_b) = (f64::from(self.count), f64::from(other.count));
        let mut merged = Self::new(self.geometry);
        merged.count = total;
        if total == 0 {
            return merged;
        }
        let total_f = f64::from(total);
        for index in 0..self.mean.len() {
            let delta = other.mean[index] - self.mean[index];
            merged.mean[index] = self.mean[index] + delta * count_b / total_f;
            merged.sum_squared_deviations[index] = self.sum_squared_deviations[index]
                + other.sum_squared_deviations[index]
                + delta * delta * count_a * count_b / total_f;
            merged.saturated_samples[index] = self.saturated_samples[index] + other.saturated_samples[index];
        }
        merged
    }

    /// Итоговая статистика.
    pub fn finish(&self) -> TemporalStats {
        let denominator = f64::from(self.count.saturating_sub(1).max(1));
        let variance = if self.count >= 2 {
            self.sum_squared_deviations
                .iter()
                .map(|sum| sum / denominator)
                .collect()
        } else {
            vec![0.0; self.mean.len()]
        };
        TemporalStats {
            geometry: self.geometry,
            frame_count: self.count,
            mean: self.mean.clone(),
            variance,
            saturated_samples: self.saturated_samples.clone(),
        }
    }
}

impl TemporalStats {
    /// Делит дисперсию каждого пикселя на множитель его позиции квадрата (поправка смещения мерцания).
    pub fn divide_variance_by_position(&mut self, divisors: &[f64; noise_model::QuadPosition::COUNT]) {
        let width = self.geometry.width as usize;
        for (index, variance) in self.variance.iter_mut().enumerate() {
            let position = self
                .geometry
                .position_of((index % width) as u32, (index / width) as u32);
            *variance /= divisors[position.index()];
        }
    }

    /// Среднее дисперсии пикселей позиции квадрата, DN² (для ожидания белого шума).
    pub fn mean_variance_of_position(&self, position: noise_model::QuadPosition) -> f64 {
        let width = self.geometry.width as usize;
        let (mut sum, mut count) = (0.0, 0u64);
        for (index, variance) in self.variance.iter().enumerate() {
            if self
                .geometry
                .position_of((index % width) as u32, (index / width) as u32)
                == position
            {
                sum += variance;
                count += 1;
            }
        }
        if count == 0 { 0.0 } else { sum / count as f64 }
    }
}

/// Накопители первой и второй половины серии.
#[derive(Debug, Clone)]
pub struct SplitAccumulators {
    /// Первая половина кадров.
    pub first_half: PixelAccumulator,
    /// Вторая половина кадров.
    pub second_half: PixelAccumulator,
}

impl SplitAccumulators {
    /// Накапливает все кадры: первые `⌊N/2⌋` — в первую половину, остальные — во вторую.
    pub fn accumulate<'a>(
        geometry: PlaneGeometry,
        frames: &'a [Vec<u16>],
        white_level: u16,
        mut correction_of_frame: impl FnMut(usize) -> Option<FrameCorrection<'a>>,
    ) -> Self {
        let split = frames.len() / 2;
        let mut first_half = PixelAccumulator::new(geometry);
        let mut second_half = PixelAccumulator::new(geometry);
        for (frame_index, frame) in frames.iter().enumerate() {
            let correction = correction_of_frame(frame_index);
            let target = if frame_index < split {
                &mut first_half
            } else {
                &mut second_half
            };
            target.push_frame(frame, white_level, correction);
        }
        Self {
            first_half,
            second_half,
        }
    }

    /// Все кадры вместе.
    pub fn all(&self) -> PixelAccumulator {
        self.first_half.merged(&self.second_half)
    }
}

#[cfg(test)]
#[path = "temporal_tests.rs"]
mod tests;
