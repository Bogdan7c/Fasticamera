//! Полосы по строкам и столбцам и связь соседних пикселей.
//!
//! # Полосы
//! * Временные: средняя по строке (столбцу) «кадр минус временное среднее пикселя» меняется от кадра к
//!   кадру сильнее, чем даёт белый шум: ожидание дисперсии такого среднего — `Σσ²_пикселей / n²`.
//!   Избыток над ожиданием — дисперсия временной полосы; в σ пикселя она сравнивается с порогом.
//!   Общий показатель `observed_to_white` — σ средней строки к белому ожиданию (1 — белый шум).
//! * Неподвижные: средние по строке (столбцу) временного среднего после вычитания плавной составляющей
//!   (окно строк одной чётности: в чётных и нечётных строках мозаики разные цвета и сигналы), минус
//!   шумовая часть `σ²/(n·N)`.
//!
//! # Связь соседей
//! Коэффициент корреляции «кадр минус среднее» у пар пикселей: тот же канал по горизонтали (через один) и по
//! вертикали, соседний другой канал по горизонтали и по вертикали, по диагонали. Вычитание среднего даёт
//! одинаковый множитель `(N − 1)/N` и в ковариации, и в дисперсиях, поэтому отношение не смещено.
//! Мультипликативное мерцание света (если оно есть) поднимает корреляции у всех пар строки.

use serde::Serialize;

use crate::geometry::PlaneGeometry;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Полосы вдоль одного направления.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct BandMeasure {
    /// σ средней строки (столбца) кадра к белому ожиданию: 1 — белый шум.
    pub observed_to_white: f64,
    /// σ временной полосы, DN (из избытка над белым ожиданием).
    pub temporal_sigma_dn: f64,
    /// σ неподвижной полосы, DN.
    pub fixed_sigma_dn: f64,
    /// σ временной полосы к σ пикселя.
    pub temporal_ratio_to_pixel: f64,
    /// σ неподвижной полосы к σ пикселя.
    pub fixed_ratio_to_pixel: f64,
    /// σ временной полосы к σ белого шума средней строки — по нему сравнивается порог.
    pub temporal_to_row_noise: f64,
    /// σ неподвижной полосы к σ белого шума средней строки.
    pub fixed_to_row_noise: f64,
}

/// Полосы области.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct BandsReport {
    /// σ одного пикселя (корень средней дисперсии), DN.
    pub pixel_sigma_dn: f64,
    /// Полосы по строкам (горизонтальные).
    pub rows: BandMeasure,
    /// Полосы по столбцам (вертикальные).
    pub columns: BandMeasure,
    /// Есть временные полосы по строкам выше порога.
    pub temporal_row_bands_present: bool,
    /// Есть неподвижные полосы по строкам выше порога.
    pub fixed_row_bands_present: bool,
    /// Есть временные полосы по столбцам выше порога.
    pub temporal_column_bands_present: bool,
    /// Есть неподвижные полосы по столбцам выше порога.
    pub fixed_column_bands_present: bool,
}

/// Корреляции соседей.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CorrelationReport {
    /// Тот же канал, сосед через один по горизонтали (смещение 2×0).
    pub same_channel_horizontal: f64,
    /// Тот же канал, сосед через один по вертикали (0×2).
    pub same_channel_vertical: f64,
    /// Другой канал, соседний по горизонтали (1×0).
    pub other_channel_horizontal: f64,
    /// Другой канал, соседний по вертикали (0×1).
    pub other_channel_vertical: f64,
    /// Диагональный сосед (1×1).
    pub diagonal: f64,
    /// Хотя бы одна корреляция по модулю выше порога.
    pub correlated_neighbours: bool,
}

/// Полосы и корреляции области. `frames` — кадры области, `stats` — их временная статистика.
pub fn measure_bands_and_correlations(
    geometry: PlaneGeometry,
    frames: &[Vec<u16>],
    stats: &TemporalStats,
    settings: &AnalysisSettings,
) -> (BandsReport, CorrelationReport) {
    let pixel_sigma = (stats.variance.iter().sum::<f64>() / stats.variance.len().max(1) as f64).sqrt();
    let rows = band_measure(Direction::Rows, geometry, frames, stats, settings, pixel_sigma);
    let columns = band_measure(Direction::Columns, geometry, frames, stats, settings, pixel_sigma);
    let threshold = settings.band_to_row_noise_threshold;
    let bands = BandsReport {
        pixel_sigma_dn: pixel_sigma,
        temporal_row_bands_present: rows.temporal_to_row_noise > threshold,
        fixed_row_bands_present: rows.fixed_to_row_noise > threshold,
        temporal_column_bands_present: columns.temporal_to_row_noise > threshold,
        fixed_column_bands_present: columns.fixed_to_row_noise > threshold,
        rows,
        columns,
    };
    (bands, measure_correlations(geometry, frames, stats, settings))
}

#[derive(Clone, Copy)]
enum Direction {
    /// Усредняем вдоль строки: получаем по числу на строку.
    Rows,
    /// Усредняем вдоль столбца.
    Columns,
}

fn band_measure(
    direction: Direction,
    geometry: PlaneGeometry,
    frames: &[Vec<u16>],
    stats: &TemporalStats,
    settings: &AnalysisSettings,
    pixel_sigma: f64,
) -> BandMeasure {
    let (width, height) = (geometry.width as usize, geometry.height as usize);
    let (lines, line_length) = match direction {
        Direction::Rows => (height, width),
        Direction::Columns => (width, height),
    };
    let frame_count = frames.len() as f64;
    // Ожидание белого шума средней линии: Σσ² линии / n².
    let mut white_variance_sum = 0.0;
    let mut fixed_means = Vec::with_capacity(lines);
    let mut noise_variance_of_fixed = 0.0;
    for line in 0..lines {
        let mut variance_sum = 0.0;
        let mut mean_sum = 0.0;
        for along in 0..line_length {
            let index = pixel_index(direction, width, line, along);
            variance_sum += stats.variance[index];
            mean_sum += stats.mean[index];
        }
        let white_of_line = variance_sum / (line_length * line_length) as f64;
        white_variance_sum += white_of_line;
        fixed_means.push(mean_sum / line_length as f64);
        noise_variance_of_fixed += white_of_line / frame_count;
    }
    let white_variance = white_variance_sum / lines as f64;
    // Временная часть: средняя по линии «кадр минус среднее пикселя», дисперсия по кадрам.
    let mut observed_variance_sum = 0.0;
    for frame in frames {
        for line in 0..lines {
            let mut sum = 0.0;
            for along in 0..line_length {
                let index = pixel_index(direction, width, line, along);
                sum += f64::from(frame[index]) - stats.mean[index];
            }
            let line_deviation = sum / line_length as f64;
            observed_variance_sum += line_deviation * line_deviation;
        }
    }
    let observed_variance = observed_variance_sum / (lines as f64 * (frame_count - 1.0).max(1.0));
    let temporal_variance = (observed_variance - white_variance).max(0.0);
    // Неподвижная часть: плавная составляющая вычитается окном линий той же чётности.
    let radius = 2 * settings.prnu_window_radius as usize;
    let fixed_variance = fixed_band_variance(&fixed_means, radius, settings) - noise_variance_of_fixed / lines as f64;
    let fixed_sigma = fixed_variance.max(0.0).sqrt();
    let temporal_sigma = temporal_variance.sqrt();
    BandMeasure {
        observed_to_white: if white_variance > 0.0 {
            (observed_variance / white_variance).sqrt()
        } else {
            0.0
        },
        temporal_sigma_dn: temporal_sigma,
        fixed_sigma_dn: fixed_sigma,
        temporal_ratio_to_pixel: ratio(temporal_sigma, pixel_sigma),
        fixed_ratio_to_pixel: ratio(fixed_sigma, pixel_sigma),
        temporal_to_row_noise: ratio(temporal_sigma, white_variance.sqrt()),
        fixed_to_row_noise: ratio(fixed_sigma, white_variance.sqrt()),
    }
}

fn ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator > 0.0 {
        numerator / denominator
    } else {
        0.0
    }
}

fn pixel_index(direction: Direction, width: usize, line: usize, along: usize) -> usize {
    match direction {
        Direction::Rows => line * width + along,
        Direction::Columns => along * width + line,
    }
}

/// Дисперсия средних линий после вычитания плавной составляющей (окно линий одной чётности, радиус в
/// линиях `radius`, переведённый в шаг по 2). Остаток окна из `K` значений имеет дисперсию `(1 − 1/K)·σ²`.
fn fixed_band_variance(line_means: &[f64], radius_lines: usize, settings: &AnalysisSettings) -> f64 {
    let radius = radius_lines / 2;
    let mut residuals = Vec::new();
    for parity in 0..2 {
        let class: Vec<f64> = line_means.iter().copied().skip(parity).step_by(2).collect();
        if class.len() <= 2 * radius {
            continue;
        }
        for center in radius..class.len() - radius {
            let window = &class[center - radius..=center + radius];
            residuals.push(class[center] - window.iter().sum::<f64>() / window.len() as f64);
        }
    }
    let window_count = (2 * radius + 1) as f64;
    crate::robust::trimmed_variance(&residuals, settings.outlier_sigma_multiplier).variance / (1.0 - 1.0 / window_count)
}

/// Корреляции соседей по остаткам «кадр минус временное среднее».
fn measure_correlations(
    geometry: PlaneGeometry,
    frames: &[Vec<u16>],
    stats: &TemporalStats,
    settings: &AnalysisSettings,
) -> CorrelationReport {
    let (width, height) = (geometry.width as usize, geometry.height as usize);
    let offsets = [(2usize, 0usize), (0, 2), (1, 0), (0, 1), (1, 1)];
    let mut cross_sums = [0.0f64; 5];
    let mut square_sums = [(0.0f64, 0.0f64); 5];
    for frame in frames {
        for (slot, (dx, dy)) in offsets.iter().enumerate() {
            for y in 0..height - dy {
                for x in 0..width - dx {
                    let first = y * width + x;
                    let second = (y + dy) * width + x + dx;
                    let a = f64::from(frame[first]) - stats.mean[first];
                    let b = f64::from(frame[second]) - stats.mean[second];
                    cross_sums[slot] += a * b;
                    square_sums[slot].0 += a * a;
                    square_sums[slot].1 += b * b;
                }
            }
        }
    }
    let coefficient = |slot: usize| {
        let denominator = (square_sums[slot].0 * square_sums[slot].1).sqrt();
        if denominator > 0.0 {
            cross_sums[slot] / denominator
        } else {
            0.0
        }
    };
    let values: [f64; 5] = std::array::from_fn(coefficient);
    CorrelationReport {
        same_channel_horizontal: values[0],
        same_channel_vertical: values[1],
        other_channel_horizontal: values[2],
        other_channel_vertical: values[3],
        diagonal: values[4],
        correlated_neighbours: values.iter().any(|value| value.abs() > settings.correlation_threshold),
    }
}
