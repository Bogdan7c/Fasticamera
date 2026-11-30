//! Мерцание света (монитор за бумагой) и поправка на него.
//!
//! # Что отделяем
//! Мерцание подсветки умножает сигнал: у строки `r` кадра `t` яркость `s·(1 + φ(t, r))` (rolling shutter
//! даёт каждой строке свою фазу). Шум строк сенсора, наоборот, ДОБАВЛЯЕТ к отсчётам строки одно и то же
//! число. В каждой строке мозаики есть два канала с разной реакцией на свет (цвет фильтра, баланс белого
//! сцены), поэтому их отклонения средних строки от временного среднего разделяются:
//! ```text
//! d_a = s_a·φ + β,   d_b = s_b·φ + β   →   φ = (d_a − d_b) / (s_a − s_b)
//! ```
//! `φ` — мультипликативная часть (мерцание), `β` — аддитивная (шум строк, он остаётся шумом: шумодав его
//! видит). Без этого разделения полосы шума строк принимались бы за свет и «поправка» вычитала бы
//! настоящий шум.
//!
//! # Критерий
//! Измеренный разброс `φ` сравнивается с ожиданием от белого шума пикселей:
//! `Var(φ̂) = (σ_a² + σ_b²) / (n·(s_a − s_b)²)` (`n` — пикселей канала в строке). Серия помечается
//! `light_flicker`, если отношение σ (по строкам и по кадрам в целом) выше порога настроек.
//!
//! # Поправка и её смещение
//! Каждая строка кадра делится: `сигнал' = сигнал / (1 + φ̂(t, r))` (только сигнал над чёрным). Но `φ̂`
//! построена из тех же пикселей, что поправляются: собственный шум пикселя на `1/n` входит в `φ̂` и
//! частично «вычитается из самого себя», а шум остальных пикселей добавляет разброс. Для пикселя канала `p`
//! (партнёр по строке `q`, `Δ = s_p − s_q`) дисперсия после поправки равна истинной, умноженной на
//! ```text
//! F_p = (1 − s_p/(n·Δ))² + (s_p/Δ)²·[ (n − 1)/n² + σ_q²/(n·σ_p²) ]
//! ```
//! Измеренная дисперсия скорректированных данных делится на `F_p` — это и есть поправка смещения
//! (для простого деления на среднее строки, `n` отсчётов, множитель — `(n − 1)/n`). Остаток — члены
//! второго порядка по `φ`.

use noise_model::QuadPosition;
use serde::Serialize;

use crate::levels::ChannelLevels;
use crate::loader::RegionFrames;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Почему оценка мерцания неприменима.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum FlickerAssessment {
    /// Света почти нет (закрытый объектив): умножать нечего, мерцание не определено.
    NotApplicable {
        /// Средний сигнал области, доля диапазона.
        mean_signal_fraction: f64,
    },
    /// У двух каналов строки одинаковая реакция на свет: мерцание не отделить от шума строк.
    ChannelsTooSimilar {
        /// Наименьший контраст каналов среди двух типов строк.
        smallest_channel_contrast: f64,
    },
    /// Ожидание белого шума нулевое или нечисловое (нулевая дисперсия пикселей, нулевой контраст строки):
    /// отношение к нему не определено, и «нет мерцания» утверждать нельзя.
    NoiseExpectationUnavailable,
    /// Оценка выполнена.
    Measured(FlickerMeasurement),
}

/// Измеренные величины мерцания области.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FlickerMeasurement {
    /// Отношение σ мультипликативных колебаний по строкам к ожиданию от белого шума (1 — нет мерцания).
    pub row_ratio: f64,
    /// То же для среднего по строкам кадра (колебание яркости кадра целиком).
    pub frame_ratio: f64,
    /// Размах колебаний яркости строк (СКО, доля сигнала) сверх шума.
    pub row_modulation_rms: f64,
    /// Размах колебаний яркости кадра целиком (СКО, доля сигнала) сверх шума.
    pub frame_modulation_rms: f64,
    /// Серия помечена `light_flicker`.
    pub light_flicker: bool,
}

/// Поправка области: множители сигнала строк по кадрам и поправка смещения дисперсии.
#[derive(Debug, Clone)]
pub struct FlickerCorrection {
    rows: usize,
    row_scale: Vec<f64>,
    /// Во сколько раз поправка искажает дисперсию позиции (`F_p`); измеренную дисперсию делят на него.
    pub variance_bias: [f64; QuadPosition::COUNT],
}

impl FlickerCorrection {
    /// Множители строк кадра `frame` (`1 / (1 + φ̂)` на каждую строку области).
    pub fn row_scale_of_frame(&self, frame: usize) -> &[f64] {
        &self.row_scale[frame * self.rows..(frame + 1) * self.rows]
    }
}

/// Итог анализа мерцания области.
#[derive(Debug, Clone)]
pub struct FlickerAnalysis {
    /// Что измерено.
    pub assessment: FlickerAssessment,
    /// Поправка — только у помеченных областей.
    pub correction: Option<FlickerCorrection>,
}

/// Средние отклонения строк: `[кадр][строка][канал строки]`.
struct RowDeviations {
    frames: usize,
    rows: usize,
    /// Отклонение среднего сигнала канала строки от своего временного среднего, DN.
    deviation: Vec<[f64; 2]>,
    /// Временное среднее сигнала канала строки, DN.
    mean_signal: Vec<[f64; 2]>,
    /// Позиции квадрата двух каналов строки.
    positions: Vec<[QuadPosition; 2]>,
}

impl RowDeviations {
    fn measure(region: &RegionFrames, levels: &ChannelLevels) -> Self {
        let geometry = region.geometry;
        let (rows, width) = (geometry.height as usize, geometry.width as usize);
        let frames = region.frames.len();
        let positions: Vec<[QuadPosition; 2]> = (0..geometry.height)
            .map(|y| [geometry.position_of(0, y), geometry.position_of(1, y)])
            .collect();
        let per_channel = (width / 2).max(1) as f64;
        let mut sums = vec![[0.0f64; 2]; frames * rows];
        for (frame_index, frame) in region.frames.iter().enumerate() {
            for (row, row_samples) in frame.chunks_exact(width).enumerate() {
                let mut channel_sum = [0.0f64; 2];
                for (x, &sample) in row_samples.iter().enumerate() {
                    let channel = x % 2;
                    channel_sum[channel] += f64::from(sample) - levels.black_of(positions[row][channel]);
                }
                sums[frame_index * rows + row] = [channel_sum[0] / per_channel, channel_sum[1] / per_channel];
            }
        }
        let mut mean_signal = vec![[0.0f64; 2]; rows];
        for frame_index in 0..frames {
            for row in 0..rows {
                for channel in 0..2 {
                    mean_signal[row][channel] += sums[frame_index * rows + row][channel] / frames as f64;
                }
            }
        }
        let deviation = sums
            .iter()
            .enumerate()
            .map(|(index, pair)| {
                let row = index % rows;
                [pair[0] - mean_signal[row][0], pair[1] - mean_signal[row][1]]
            })
            .collect();
        Self {
            frames,
            rows,
            deviation,
            mean_signal,
            positions,
        }
    }
}

/// Оценивает мерцание области и, если серия помечена, строит поправку. `raw_stats` — сырая временная
/// статистика (ожидание белого шума берётся из неё).
pub fn analyze_flicker(
    region: &RegionFrames,
    levels: &ChannelLevels,
    raw_stats: &TemporalStats,
    settings: &AnalysisSettings,
) -> FlickerAnalysis {
    let measured = RowDeviations::measure(region, levels);
    let rows = measured.rows;
    let mean_range = QuadPosition::all().iter().map(|p| levels.range_of(*p)).sum::<f64>() / 4.0;
    let mean_signal_dn = measured.mean_signal.iter().map(|pair| pair[0] + pair[1]).sum::<f64>() / (2 * rows) as f64;
    let mean_signal_fraction = mean_signal_dn / mean_range;
    if mean_signal_fraction < settings.flicker_min_signal_fraction {
        return FlickerAnalysis {
            assessment: FlickerAssessment::NotApplicable { mean_signal_fraction },
            correction: None,
        };
    }
    // Контраст каналов — отдельно для чётных и нечётных строк (в них разные пары цветов).
    let smallest_contrast = [0usize, 1]
        .iter()
        .filter_map(|&parity| {
            let contrasts: Vec<f64> = (parity..rows)
                .step_by(2)
                .map(|row| {
                    let [a, b] = measured.mean_signal[row];
                    (a - b).abs() / (a + b).abs().max(f64::MIN_POSITIVE)
                })
                .collect();
            (!contrasts.is_empty()).then(|| contrasts.iter().sum::<f64>() / contrasts.len() as f64)
        })
        .fold(f64::INFINITY, f64::min);
    if smallest_contrast < settings.flicker_min_channel_contrast {
        return FlickerAnalysis {
            assessment: FlickerAssessment::ChannelsTooSimilar {
                smallest_channel_contrast: smallest_contrast,
            },
            correction: None,
        };
    }

    let frames = measured.frames;
    let per_channel = (region.geometry.width / 2).max(1) as f64;
    let position_variance = QuadPosition::all().map(|p| raw_stats.mean_variance_of_position(p));
    // φ̂ и ожидаемая дисперсия её шума по строкам.
    let mut modulation = vec![0.0f64; frames * rows];
    let mut expected_variance_per_row = vec![0.0f64; rows];
    for row in 0..rows {
        let [a, b] = measured.mean_signal[row];
        let delta = a - b;
        let [position_a, position_b] = measured.positions[row];
        expected_variance_per_row[row] = (position_variance[position_a.index()]
            + position_variance[position_b.index()])
            / (per_channel * delta * delta);
        for frame in 0..frames {
            let [deviation_a, deviation_b] = measured.deviation[frame * rows + row];
            modulation[frame * rows + row] = (deviation_a - deviation_b) / delta;
        }
    }
    let unbias = frames as f64 / (frames as f64 - 1.0).max(1.0);
    let observed_row_variance = modulation.iter().map(|m| m * m).sum::<f64>() * unbias / (frames * rows) as f64;
    let expected_row_variance = expected_variance_per_row.iter().sum::<f64>() / rows as f64;
    let frame_means: Vec<f64> = (0..frames)
        .map(|frame| modulation[frame * rows..(frame + 1) * rows].iter().sum::<f64>() / rows as f64)
        .collect();
    let observed_frame_variance = frame_means.iter().map(|m| m * m).sum::<f64>() * unbias / frames as f64;
    let expected_frame_variance = expected_variance_per_row.iter().sum::<f64>() / (rows * rows) as f64;
    let defined = |value: f64| value.is_finite() && value > 0.0;
    if !(defined(expected_row_variance) && defined(expected_frame_variance))
        || !(observed_row_variance.is_finite() && observed_frame_variance.is_finite())
    {
        return FlickerAnalysis {
            assessment: FlickerAssessment::NoiseExpectationUnavailable,
            correction: None,
        };
    }
    let row_ratio = (observed_row_variance / expected_row_variance).sqrt();
    let frame_ratio = (observed_frame_variance / expected_frame_variance).sqrt();
    let light_flicker = row_ratio > settings.flicker_ratio_threshold || frame_ratio > settings.flicker_ratio_threshold;
    let measurement = FlickerMeasurement {
        row_ratio,
        frame_ratio,
        row_modulation_rms: (observed_row_variance - expected_row_variance).max(0.0).sqrt(),
        frame_modulation_rms: (observed_frame_variance - expected_frame_variance).max(0.0).sqrt(),
        light_flicker,
    };
    let correction = light_flicker.then(|| build_correction(&measured, &modulation, &position_variance, per_channel));
    FlickerAnalysis {
        assessment: FlickerAssessment::Measured(measurement),
        correction,
    }
}

/// Множители строк и поправка смещения дисперсии `F_p`.
fn build_correction(
    measured: &RowDeviations,
    modulation: &[f64],
    position_variance: &[f64; QuadPosition::COUNT],
    per_channel: f64,
) -> FlickerCorrection {
    let rows = measured.rows;
    let row_scale = modulation.iter().map(|phi| 1.0 / (1.0 + phi)).collect();
    // Средние сигналы позиций по строкам своего типа (чётные/нечётные строки хранят свои пары позиций).
    let mut signal_sum = [0.0f64; QuadPosition::COUNT];
    let mut signal_rows = [0usize; QuadPosition::COUNT];
    for row in 0..rows {
        for channel in 0..2 {
            let position = measured.positions[row][channel].index();
            signal_sum[position] += measured.mean_signal[row][channel];
            signal_rows[position] += 1;
        }
    }
    let mean_signal = std::array::from_fn::<f64, 4, _>(|p| signal_sum[p] / signal_rows[p].max(1) as f64);
    let mut variance_bias = [1.0f64; QuadPosition::COUNT];
    for position in QuadPosition::all() {
        let index = position.index();
        // Партнёр по строке: позиции квадрата соседние по x (0↔1, 2↔3).
        let partner = index ^ 1;
        let delta = mean_signal[index] - mean_signal[partner];
        if delta == 0.0 || position_variance[index] <= 0.0 {
            continue;
        }
        let n = per_channel;
        let own_weight = 1.0 - mean_signal[index] / (n * delta);
        let leaked_noise = (mean_signal[index] / delta).powi(2)
            * ((n - 1.0) / (n * n) + position_variance[partner] / (n * position_variance[index]));
        variance_bias[index] = own_weight * own_weight + leaked_noise;
    }
    FlickerCorrection {
        rows,
        row_scale,
        variance_bias,
    }
}

#[cfg(test)]
#[path = "flicker_tests.rs"]
mod tests;
