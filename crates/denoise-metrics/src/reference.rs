//! Эталон «чистого кадра»: среднее неподвижной серии и оценка его собственного остаточного шума.
//!
//! Среднее N кадров несёт шум в √N раз меньше одного кадра, но не нулевой. Меры остаточного
//! шума вычитают дисперсию этого шума и честно сообщают, сколько вычли, — иначе хороший
//! шумодав «проигрывал» бы сам себе из-за шума эталона.
//!
//! Среднее и дисперсия копятся по алгоритму Уэлфорда (устойчив к большим N и малым разбросам),
//! по квадратам 2×2 в трёх каналах (яркость, R − G, B − G): среднее линейно, поэтому среднее
//! разложенных каналов равно разложению среднего.

use crate::error::MetricsError;
use crate::plane::{MosaicPlane, PlaneShape, QuadPlanes};

/// Бегущие среднее и сумма квадратов отклонений одного канала по квадратам.
struct RunningChannel {
    mean: Vec<f64>,
    sum_squared_deviation: Vec<f64>,
}

impl RunningChannel {
    fn new(len: usize) -> Self {
        Self {
            mean: vec![0.0; len],
            sum_squared_deviation: vec![0.0; len],
        }
    }

    /// Добавляет очередной кадр; `frame_number` — его номер, считая с 1.
    fn push(&mut self, values: &[f32], frame_number: f64) {
        for ((mean, deviation_sum), &value) in self.mean.iter_mut().zip(&mut self.sum_squared_deviation).zip(values) {
            let value = f64::from(value);
            let delta = value - *mean;
            *mean += delta / frame_number;
            *deviation_sum += delta * (value - *mean);
        }
    }

    fn mean_as_f32(&self) -> Vec<f32> {
        self.mean.iter().map(|&mean| mean as f32).collect()
    }

    /// Дисперсия СРЕДНЕГО: выборочная дисперсия кадров (делитель N−1), делённая на N.
    fn variance_of_mean(&self, frame_count: usize) -> Vec<f32> {
        let frames = frame_count as f64;
        self.sum_squared_deviation
            .iter()
            .map(|&deviation_sum| (deviation_sum / ((frames - 1.0) * frames)) as f32)
            .collect()
    }
}

struct BuilderState {
    shape: PlaneShape,
    frame_count: usize,
    luma: RunningChannel,
    red_minus_green: RunningChannel,
    blue_minus_green: RunningChannel,
}

/// Накопитель эталона: кадры серии добавляются по одному.
#[derive(Default)]
pub struct ReferenceBuilder {
    state: Option<BuilderState>,
}

impl ReferenceBuilder {
    /// Пустой накопитель; форма эталона задаётся первым добавленным кадром.
    pub fn new() -> Self {
        Self::default()
    }

    /// Сколько кадров уже добавлено.
    pub fn frame_count(&self) -> usize {
        self.state.as_ref().map_or(0, |state| state.frame_count)
    }

    /// Добавляет кадр. Размер и раскладка должны совпадать с первым кадром, иначе ошибка,
    /// и накопитель остаётся как был.
    pub fn add_frame(&mut self, frame: &MosaicPlane) -> Result<(), MetricsError> {
        let quad_count = frame.shape().quad_count();
        let state = self.state.get_or_insert_with(|| BuilderState {
            shape: frame.shape(),
            frame_count: 0,
            luma: RunningChannel::new(quad_count),
            red_minus_green: RunningChannel::new(quad_count),
            blue_minus_green: RunningChannel::new(quad_count),
        });
        state.shape.ensure_matches(frame.shape())?;
        let quads = frame.to_quads();
        state.frame_count += 1;
        let frame_number = state.frame_count as f64;
        state.luma.push(quads.luma(), frame_number);
        state.red_minus_green.push(quads.red_minus_green(), frame_number);
        state.blue_minus_green.push(quads.blue_minus_green(), frame_number);
        Ok(())
    }

    /// Завершает накопление. Нужно не меньше двух кадров: по одному нельзя оценить шум эталона.
    pub fn finish(self) -> Result<CleanReference, MetricsError> {
        let state = self.state.ok_or(MetricsError::EmptyReference)?;
        if state.frame_count < 2 {
            return Err(MetricsError::TooFewReferenceFrames {
                frames: state.frame_count,
            });
        }
        let (quad_width, quad_height) = (state.shape.width / 2, state.shape.height / 2);
        let count = state.frame_count;
        Ok(CleanReference {
            shape: state.shape,
            frame_count: count,
            mean: QuadPlanes::from_channels(
                quad_width,
                quad_height,
                state.luma.mean_as_f32(),
                state.red_minus_green.mean_as_f32(),
                state.blue_minus_green.mean_as_f32(),
            ),
            variance_of_mean: QuadPlanes::from_channels(
                quad_width,
                quad_height,
                state.luma.variance_of_mean(count),
                state.red_minus_green.variance_of_mean(count),
                state.blue_minus_green.variance_of_mean(count),
            ),
        })
    }
}

/// Эталон: среднее серии по квадратам и дисперсия этого среднего (по тем же каналам).
#[derive(Clone, Debug)]
pub struct CleanReference {
    shape: PlaneShape,
    frame_count: usize,
    mean: QuadPlanes,
    variance_of_mean: QuadPlanes,
}

impl CleanReference {
    /// Размер и раскладка кадров, из которых построен эталон.
    pub fn shape(&self) -> PlaneShape {
        self.shape
    }

    /// Число кадров N в серии.
    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// Среднее серии по квадратам (яркость, R − G, B − G).
    pub fn mean_quads(&self) -> &QuadPlanes {
        &self.mean
    }

    /// Оценка дисперсии самого среднего по квадратам: `выборочная дисперсия кадров / N`.
    /// Оценка по одному квадрату шумная (N−1 степеней свободы); значимой она становится
    /// при усреднении по зоне, как это и делают меры.
    pub fn variance_of_mean_quads(&self) -> &QuadPlanes {
        &self.variance_of_mean
    }
}

#[cfg(test)]
#[path = "reference_tests.rs"]
mod tests;
