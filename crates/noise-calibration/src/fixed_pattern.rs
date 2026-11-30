//! Неподвижный узор: DSNU по закрытому объективу и PRNU по ровному полю.
//!
//! Временное среднее пикселя по `N` кадрам содержит узор и остаток шума: `Var_пространственная(m) =
//! σ²_узор + σ²_шум/N`. Узор — то, что НЕ усредняется по кадрам и поэтому не лечится временным шумодавом.
//!
//! * DSNU (тёмный узор): дисперсия временных средних одной позиции квадрата минус шумовая часть.
//! * PRNU (разброс чувствительности): то же после вычитания плавной составляющей — локального среднего окна
//!   того же канала радиуса `prnu_window_radius` (виньетирование и градиент света уходят). Остаток от
//!   вычитания среднего окна из `K` отсчётов имеет дисперсию `(1 − 1/K)·(σ²_узор + σ²_шум/N)`, на это
//!   множитель и делится. Результат — в долях сигнала над чёрным.
//!
//! Горячие пиксели исключаются робастно (MAD, см. [`crate::robust`]) и считаются отдельно.

use noise_model::QuadPosition;
use serde::Serialize;

use crate::levels::ChannelLevels;
use crate::robust::trimmed_variance;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Какой узор измеряем.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternKind {
    /// Тёмный узор (закрытый объектив): разброс чёрного по пикселям.
    Dsnu,
    /// Узор чувствительности (ровное поле): разброс отклика по пикселям после плавной составляющей.
    Prnu,
}

/// Хватило ли данных, чтобы судить об узоре: «мало данных» не то же самое, что «узора нет».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternAvailability {
    /// Узор измерен по достаточному числу пикселей каждой позиции.
    Measured,
    /// У хотя бы одной позиции меньше двух пригодных пикселей (область мала для окна PRNU и т. п.):
    /// `pattern_present` в этом случае ничего не утверждает.
    InsufficientData,
}

/// Неподвижный узор одной позиции квадрата.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FixedPatternChannel {
    /// σ узора, DN.
    pub pattern_sigma_dn: f64,
    /// σ узора в долях сигнала над чёрным (для PRNU; для DSNU — `None`: сигнала нет).
    pub pattern_fraction_of_signal: Option<f64>,
    /// Временное σ одного пикселя (корень средней дисперсии), DN.
    pub temporal_sigma_dn: f64,
    /// Отношение σ узора к временному σ — по нему сравнивается порог.
    pub ratio_to_temporal: f64,
    /// Сколько пикселей отброшено как выбросы.
    pub outliers_excluded: usize,
    /// Сколько пикселей позиции пошло в оценку (без выбросов).
    pub pixels_evaluated: usize,
}

/// Неподвижный узор области по четырём позициям.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FixedPatternReport {
    /// Вид узора.
    pub kind: PatternKind,
    /// Позиции квадрата `0..4`.
    pub channels: [FixedPatternChannel; QuadPosition::COUNT],
    /// Хватило ли данных; при `InsufficientData` поле `pattern_present` не имеет смысла.
    pub availability: PatternAvailability,
    /// Есть ли узор: отношение к временному σ выше порога настроек хотя бы в одной позиции.
    pub pattern_present: bool,
}

/// DSNU области: разброс временных средних внутри позиции квадрата.
pub fn measure_dsnu(stats: &TemporalStats, settings: &AnalysisSettings) -> FixedPatternReport {
    let width = stats.geometry.width as usize;
    let channels = QuadPosition::all().map(|position| {
        let (means, variances): (Vec<f64>, Vec<f64>) = stats
            .mean
            .iter()
            .zip(&stats.variance)
            .enumerate()
            .filter(|(index, _)| {
                stats
                    .geometry
                    .position_of((index % width) as u32, (index / width) as u32)
                    == position
            })
            .map(|(_, (mean, variance))| (*mean, *variance))
            .unzip();
        channel_report(&means, &variances, f64::from(stats.frame_count), 1.0, None, settings)
    });
    report(PatternKind::Dsnu, channels, settings)
}

/// PRNU области: разброс временных средних после вычитания плавной составляющей.
pub fn measure_prnu(stats: &TemporalStats, levels: &ChannelLevels, settings: &AnalysisSettings) -> FixedPatternReport {
    let channels = QuadPosition::all().map(|position| {
        let lattice = PositionLattice::of(stats, position);
        let radius = settings.prnu_window_radius as usize;
        let (residuals, variances, mean_signal) = lattice.high_pass(radius, levels.black_of(position));
        let window = (2 * radius + 1).pow(2) as f64;
        channel_report(
            &residuals,
            &variances,
            f64::from(stats.frame_count),
            1.0 - 1.0 / window,
            Some(mean_signal),
            settings,
        )
    });
    report(PatternKind::Prnu, channels, settings)
}

/// Меньше стольких пикселей дисперсию узора оценивать нельзя (нужны хотя бы две точки для дисперсии).
const MIN_PIXELS_PER_CHANNEL: usize = 2;

/// Одна позиция квадрата как плотная решётка `(ширина/2) × (высота/2)`: средние и дисперсии.
struct PositionLattice {
    columns: usize,
    rows: usize,
    mean: Vec<f64>,
    variance: Vec<f64>,
}

impl PositionLattice {
    fn of(stats: &TemporalStats, position: QuadPosition) -> Self {
        let width = stats.geometry.width as usize;
        let height = stats.geometry.height as usize;
        let mut lattice = Self {
            columns: 0,
            rows: 0,
            mean: Vec::new(),
            variance: Vec::new(),
        };
        // Начало решётки позиции: клетка 2×2 с этой позицией в самом начале области.
        let origin = [(0u32, 0u32), (1, 0), (0, 1), (1, 1)]
            .into_iter()
            .find(|(x, y)| stats.geometry.position_of(*x, *y) == position);
        let Some((start_x, start_y)) = origin.map(|(x, y)| (x as usize, y as usize)) else {
            return lattice;
        };
        lattice.columns = (width - start_x).div_ceil(2);
        lattice.rows = (height - start_y).div_ceil(2);
        for row in 0..lattice.rows {
            for column in 0..lattice.columns {
                let index = (start_y + 2 * row) * width + start_x + 2 * column;
                lattice.mean.push(stats.mean[index]);
                lattice.variance.push(stats.variance[index]);
            }
        }
        lattice
    }

    /// Остатки «среднее минус среднее окна» во внутренних точках (окно целиком внутри решётки),
    /// дисперсии тех же пикселей и средний сигнал над чёрным `black_dn`.
    fn high_pass(&self, radius: usize, black_dn: f64) -> (Vec<f64>, Vec<f64>, f64) {
        let (mut residuals, mut variances) = (Vec::new(), Vec::new());
        let mut signal_sum = 0.0;
        if self.columns <= 2 * radius || self.rows <= 2 * radius {
            return (residuals, variances, 0.0);
        }
        let side = 2 * radius + 1;
        let window = (side * side) as f64;
        // Интегральное изображение: сумма окна за четыре обращения.
        let stride = self.columns + 1;
        let mut integral = vec![0.0f64; stride * (self.rows + 1)];
        for row in 0..self.rows {
            let mut row_sum = 0.0;
            for column in 0..self.columns {
                row_sum += self.mean[row * self.columns + column];
                integral[(row + 1) * stride + column + 1] = integral[row * stride + column + 1] + row_sum;
            }
        }
        for row in radius..self.rows - radius {
            for column in radius..self.columns - radius {
                let (top, left) = (row - radius, column - radius);
                let (bottom, right) = (row + radius + 1, column + radius + 1);
                let sum = integral[bottom * stride + right]
                    - integral[top * stride + right]
                    - integral[bottom * stride + left]
                    + integral[top * stride + left];
                let index = row * self.columns + column;
                residuals.push(self.mean[index] - sum / window);
                variances.push(self.variance[index]);
                signal_sum += self.mean[index] - black_dn;
            }
        }
        let mean_signal = signal_sum / residuals.len().max(1) as f64;
        (residuals, variances, mean_signal)
    }
}

/// σ узора одной позиции по остаткам и дисперсиям. `residual_gain` — множитель дисперсии остатков
/// относительно полной (`1 − 1/K` для окна, 1 для DSNU).
fn channel_report(
    residuals: &[f64],
    variances: &[f64],
    frame_count: f64,
    residual_gain: f64,
    mean_signal: Option<f64>,
    settings: &AnalysisSettings,
) -> FixedPatternChannel {
    let trimmed = trimmed_variance(residuals, settings.outlier_sigma_multiplier);
    let mean_temporal_variance = if variances.is_empty() {
        0.0
    } else {
        variances.iter().sum::<f64>() / variances.len() as f64
    };
    let pattern_variance = (trimmed.variance / residual_gain - mean_temporal_variance / frame_count).max(0.0);
    let pattern_sigma_dn = pattern_variance.sqrt();
    let temporal_sigma_dn = mean_temporal_variance.sqrt();
    FixedPatternChannel {
        pattern_sigma_dn,
        pattern_fraction_of_signal: mean_signal
            .filter(|signal| *signal > 0.0)
            .map(|signal| pattern_sigma_dn / signal),
        temporal_sigma_dn,
        ratio_to_temporal: if temporal_sigma_dn > 0.0 {
            pattern_sigma_dn / temporal_sigma_dn
        } else {
            0.0
        },
        outliers_excluded: trimmed.excluded,
        pixels_evaluated: trimmed.kept,
    }
}

fn report(kind: PatternKind, channels: [FixedPatternChannel; 4], settings: &AnalysisSettings) -> FixedPatternReport {
    let enough_data = channels
        .iter()
        .all(|channel| channel.pixels_evaluated >= MIN_PIXELS_PER_CHANNEL);
    FixedPatternReport {
        kind,
        availability: if enough_data {
            PatternAvailability::Measured
        } else {
            PatternAvailability::InsufficientData
        },
        pattern_present: enough_data
            && channels
                .iter()
                .any(|channel| channel.ratio_to_temporal > settings.fixed_pattern_ratio_threshold),
        channels,
    }
}

#[cfg(test)]
#[path = "fixed_pattern_tests.rs"]
mod tests;
