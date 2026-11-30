//! Сводка по серии: из записей пар получается отчёт серии. Только арифметика над готовыми записями —
//! ни чтения файлов, ни совмещения.

use camera_motion::OpticalStabilization;

use crate::axes_fit::{AxesObservation, fit_axes};
use crate::clock_scan::ClockScanResult;
use crate::gyro_track::GyroMotionFacts;
use crate::pair_record::{ImageMeasure, ImageSide, PairAdjacency, PairRecord, ProductProvenance, ProductSide};
use crate::probes::{Probe, Shift};
use crate::report::{
    AxesResult, AxisGains, ClockEstimate, FlickerStats, MotionClass, PairCounts, ProductStats, ResidualStats,
    ScatterVsMotion, SeriesReport, ShutterStats, SkippedPair, StabilizationAbsorbed,
};
use crate::series_source::SeriesFacts;
use crate::settings::{MeasureSettings, MotionClassThresholds};
use crate::stats::{Quantiles, finite, median};
use crate::tile_rings::ring_ratios;

/// Всё, что нужно для отчёта серии.
pub struct SeriesInputs<'a> {
    pub source: &'a SeriesFacts,
    pub settings: &'a MeasureSettings,
    /// Все пары серии подряд (в том числе через пропуск записи).
    pub pairs: Vec<PairRecord>,
    /// Сколько пар не взято из-за `--max-pairs`.
    pub left_out_by_limit: usize,
    pub clock_scan: ClockScanResult,
    pub gyro_motion: GyroMotionFacts,
    /// Класть ли записи пар в отчёт.
    pub include_pair_details: bool,
}

/// Класс движения по среднеквадратичной угловой скорости.
pub fn classify_motion(rms_rad_per_s: Option<f64>, thresholds: &MotionClassThresholds) -> MotionClass {
    match rms_rad_per_s {
        None => MotionClass::Unknown,
        Some(rms) if rms < thresholds.still_below => MotionClass::Still,
        Some(rms) if rms < thresholds.hand_shake_below => MotionClass::HandShake,
        Some(rms) if rms < thresholds.slow_motion_below => MotionClass::SlowMotion,
        Some(_) => MotionClass::FastMotion,
    }
}

/// Строит отчёт серии.
pub fn summarize_series(inputs: SeriesInputs<'_>) -> SeriesReport {
    let SeriesInputs {
        source,
        settings,
        pairs,
        left_out_by_limit,
        clock_scan,
        gyro_motion,
        include_pair_details,
    } = inputs;
    let adjacent: Vec<&PairRecord> = pairs
        .iter()
        .filter(|pair| pair.adjacency == PairAdjacency::Adjacent)
        .collect();
    let counts = count_pairs(&pairs, &adjacent, left_out_by_limit);
    let image_shift = Quantiles::of(
        &adjacent
            .iter()
            .filter_map(|pair| pair.image_center().map(Shift::norm))
            .collect::<Vec<_>>(),
    );
    let gyro_shift = Quantiles::of(
        &adjacent
            .iter()
            .filter_map(|pair| pair.gyro_measure().map(|gyro| gyro.one_band.at(Probe::Center).norm()))
            .collect::<Vec<_>>(),
    );
    let moving_enough = gyro_shift.p50.is_some_and(|shift| shift >= settings.min_motion_px);
    let stabilization_interferes = source.stabilization() == OpticalStabilization::ActiveUnreported;
    let clock_result = if moving_enough {
        clock_scan
    } else {
        ClockScanResult::NotEstimated {
            reason: format!(
                "мало движения: медиана сдвига центра по гироскопу {} px, нужно не меньше {} px",
                gyro_shift.p50.map_or("нет".to_owned(), |value| format!("{value:.2}")),
                settings.min_motion_px
            ),
        }
    };
    SeriesReport {
        series_id: source.entry.series_id.clone(),
        scene: source.entry.scene.clone(),
        camera: source.entry.camera.clone(),
        facing: format!("{:?}", source.facing).to_lowercase(),
        stabilization: match source.stabilization() {
            OpticalStabilization::Absent => "absent",
            OpticalStabilization::ActiveUnreported => "active_unreported",
        }
        .to_owned(),
        iso: source.entry.iso,
        area: source.area.clone(),
        motion_class: classify_motion(gyro_motion.rms_rad_per_s, &settings.class),
        gyro_motion,
        pairs: counts,
        image_shift,
        gyro_shift,
        residual: residual_stats(&adjacent),
        shutter: shutter_stats(&adjacent),
        stabilization_absorbed: stabilization_absorbed(&adjacent, settings, ImageAnswer::Truth),
        stabilization_absorbed_product_path: stabilization_absorbed(&adjacent, settings, ImageAnswer::ProductPath),
        axis_gains: axis_gains(&adjacent, settings),
        rings: ring_ratios(
            &adjacent
                .iter()
                .flat_map(|pair| pair.tile_samples.iter().copied())
                .collect::<Vec<_>>(),
            &settings.rings,
            settings.ring_min_gyro_energy_px2,
        ),
        scatter: scatter_vs_motion(&adjacent, settings),
        clock: ClockEstimate {
            scan: clock_result,
            stabilization_interferes,
        },
        axes: axes_result(&adjacent, source, settings, stabilization_interferes),
        outlier_tile_share: outlier_share(&adjacent),
        moving_block_share: Quantiles::of(
            &adjacent
                .iter()
                .filter_map(|pair| pair.moving.map(|moving| moving.moving_block_share))
                .collect::<Vec<_>>(),
        ),
        flicker: flicker_stats(&adjacent, settings),
        product: product_stats(&adjacent),
        reader_warnings: source.reader_warnings,
        pair_details: include_pair_details.then(|| pairs.clone()),
    }
}

fn count_pairs(all: &[PairRecord], adjacent: &[&PairRecord], left_out_by_limit: usize) -> PairCounts {
    PairCounts {
        adjacent: adjacent.len(),
        usable: adjacent.iter().filter(|pair| pair.both_measures().is_some()).count(),
        no_truth: adjacent
            .iter()
            .filter(|pair| matches!(pair.image, ImageSide::NoTruth { .. }))
            .count(),
        gyro_unavailable: adjacent.iter().filter(|pair| pair.gyro_measure().is_none()).count(),
        across_recording_gap: all
            .iter()
            .filter_map(|pair| match pair.adjacency {
                PairAdjacency::AcrossRecordingGap { missing_frames } => Some(SkippedPair {
                    reference_frame: pair.reference_frame,
                    target_frame: pair.target_frame,
                    missing_frames,
                }),
                PairAdjacency::Adjacent => None,
            })
            .collect(),
        left_out_by_limit,
    }
}

fn residual_stats(adjacent: &[&PairRecord]) -> ResidualStats {
    let mut centers = Vec::new();
    let mut edges = Vec::new();
    let mut product_centers = Vec::new();
    let mut product_edges = Vec::new();
    for (image, gyro) in adjacent.iter().filter_map(|pair| pair.both_measures()) {
        let difference = gyro.one_band.minus(&image.shifts);
        centers.push(difference.at(Probe::Center).norm());
        edges.push(difference.worst_corner_norm());
        if let Some(product_path) = image.product_path.shifts() {
            let product_difference = gyro.one_band.minus(product_path);
            product_centers.push(product_difference.at(Probe::Center).norm());
            product_edges.push(product_difference.worst_corner_norm());
        }
    }
    ResidualStats {
        center: Quantiles::of(&centers),
        edges: Quantiles::of(&edges),
        center_vs_product_path: Quantiles::of(&product_centers),
        edges_vs_product_path: Quantiles::of(&product_edges),
    }
}

fn shutter_stats(adjacent: &[&PairRecord]) -> ShutterStats {
    let mut image_tb = Vec::new();
    let mut gyro_tb = Vec::new();
    let mut one_band = Vec::new();
    let mut banded = Vec::new();
    for pair in adjacent {
        if let Some(image) = pair.image_measure() {
            image_tb.push(image.shifts.top_minus_bottom_norm());
        }
        if let Some(gyro) = pair.gyro_measure() {
            gyro_tb.push(gyro.banded.top_minus_bottom_norm());
        }
        if let Some((image, gyro)) = pair.both_measures() {
            one_band.push(gyro.one_band.minus(&image.shifts).top_bottom_rms());
            banded.push(gyro.banded.minus(&image.shifts).top_bottom_rms());
        }
    }
    let (one_band, banded) = (Quantiles::of(&one_band), Quantiles::of(&banded));
    let banded_improvement = match (one_band.p50, banded.p50) {
        (Some(one), Some(many)) if one > 0.0 => finite(1.0 - many / one),
        _ => None,
    };
    ShutterStats {
        image_top_minus_bottom: Quantiles::of(&image_tb),
        gyro_banded_top_minus_bottom: Quantiles::of(&gyro_tb),
        residual_one_band: one_band,
        residual_banded: banded,
        banded_improvement,
    }
}

/// Какой ответ картинки сравнивать с гироскопом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageAnswer {
    /// Правда — совмещение «с нуля»: вывод не опирается на гироскоп.
    Truth,
    /// Путь продукта — совмещение от подсказки гироскопа (для сравнения, не для вывода).
    ProductPath,
}

fn image_center_of(image: &ImageMeasure, answer: ImageAnswer) -> Option<Shift> {
    match answer {
        ImageAnswer::Truth => Some(image.shifts.at(Probe::Center)),
        ImageAnswer::ProductPath => image.product_path.shifts().map(|shifts| shifts.at(Probe::Center)),
    }
}

/// `1 − k`, где `k` минимизирует `Σ|image − k·gyro|²` по центрам всех пар (МНК через ноль).
fn stabilization_absorbed(
    adjacent: &[&PairRecord],
    settings: &MeasureSettings,
    answer: ImageAnswer,
) -> StabilizationAbsorbed {
    let (mut cross, mut gyro_energy, mut pairs_used) = (0.0f64, 0.0f64, 0usize);
    for (image, gyro) in adjacent.iter().filter_map(|pair| pair.both_measures()) {
        let Some(image_center) = image_center_of(image, answer) else {
            continue;
        };
        let gyro_center = gyro.one_band.at(Probe::Center);
        cross += image_center.x * gyro_center.x + image_center.y * gyro_center.y;
        gyro_energy += gyro_center.x.powi(2) + gyro_center.y.powi(2);
        pairs_used += 1;
    }
    let rms_gyro_shift = if pairs_used == 0 {
        0.0
    } else {
        (gyro_energy / pairs_used as f64).sqrt()
    };
    if pairs_used == 0 || rms_gyro_shift < settings.min_motion_px {
        return StabilizationAbsorbed::NotMeasured {
            reason: format!(
                "мало движения по гироскопу (среднеквадратичный сдвиг центра {rms_gyro_shift:.2} px, нужно не меньше {} px)",
                settings.min_motion_px
            ),
        };
    }
    StabilizationAbsorbed::Measured {
        fraction: 1.0 - cross / gyro_energy,
        pairs_used,
    }
}

fn axes_result(
    adjacent: &[&PairRecord],
    source: &SeriesFacts,
    settings: &MeasureSettings,
    stabilization_interferes: bool,
) -> AxesResult {
    if stabilization_interferes {
        return AxesResult::NotFitted(crate::axes_fit::AxesNotFitted {
            reason: "стабилизация объектива двигает картинку не так, как гироскоп: оси сверяются на камерах без неё"
                .to_owned(),
        });
    }
    let observations: Vec<AxesObservation> = adjacent
        .iter()
        .filter_map(|pair| pair.both_measures())
        .map(|(image, gyro)| AxesObservation {
            rotation_device_rad: gyro.rotation_device_rad,
            // Оси и фокус сверяются только с правдой — картинкой «с нуля»: вывод не опирается на гироскоп.
            image_center: image.shifts.at(Probe::Center),
        })
        .collect();
    match fit_axes(&observations, &source.geometry, settings) {
        Ok(fit) => AxesResult::Fitted(fit),
        Err(reason) => AxesResult::NotFitted(reason),
    }
}

fn outlier_share(adjacent: &[&PairRecord]) -> Option<f64> {
    let (mut outliers, mut judged) = (0u64, 0u64);
    for image in adjacent.iter().filter_map(|pair| pair.image_measure()) {
        outliers += u64::from(image.outlier_tiles);
        judged += u64::from(image.outlier_tiles) + u64::from(image.inlier_tiles);
    }
    (judged > 0).then(|| outliers as f64 / judged as f64)
}

fn flicker_stats(adjacent: &[&PairRecord], settings: &MeasureSettings) -> FlickerStats {
    let swings: Vec<f64> = adjacent
        .iter()
        .filter_map(|pair| pair.moving.and_then(|moving| moving.row_swing))
        .collect();
    let swing = Quantiles::of(&swings);
    FlickerStats {
        flagged: swing.p50.is_some_and(|value| value > settings.flicker_warning_swing),
        swing,
    }
}

fn product_stats(adjacent: &[&PairRecord]) -> ProductStats {
    let (mut refined, mut gyro_only, mut image_only, mut unavailable) = (0, 0, 0, 0);
    let (mut hinted_differences, mut free_differences) = (Vec::new(), Vec::new());
    for pair in adjacent {
        match &pair.product {
            ProductSide::Ready {
                provenance,
                center_difference_to_hinted_image_px,
                center_difference_to_free_image_px,
                ..
            } => {
                match provenance {
                    ProductProvenance::GyroRefinedByImage => refined += 1,
                    ProductProvenance::Gyro => gyro_only += 1,
                    ProductProvenance::ImageOnly => image_only += 1,
                }
                hinted_differences.extend(center_difference_to_hinted_image_px);
                free_differences.extend(center_difference_to_free_image_px);
            }
            ProductSide::Unavailable { .. } => unavailable += 1,
            ProductSide::NotApplicable => {}
        }
    }
    ProductStats {
        gyro_refined_by_image: refined,
        gyro_only,
        image_only,
        unavailable,
        center_difference_to_hinted_image: Quantiles::of(&hinted_differences),
        center_difference_to_free_image: Quantiles::of(&free_differences),
    }
}

/// Отношение «картинка / гироскоп» по осям буфера через ноль, по правде (картинке «с нуля»).
fn axis_gains(adjacent: &[&PairRecord], settings: &MeasureSettings) -> AxisGains {
    let (mut cross_x, mut energy_x, mut cross_y, mut energy_y) = (0.0, 0.0, 0.0, 0.0);
    for (image, gyro) in adjacent.iter().filter_map(|pair| pair.both_measures()) {
        let truth = image.shifts.at(Probe::Center);
        let gyro_center = gyro.one_band.at(Probe::Center);
        cross_x += truth.x * gyro_center.x;
        energy_x += gyro_center.x * gyro_center.x;
        cross_y += truth.y * gyro_center.y;
        energy_y += gyro_center.y * gyro_center.y;
    }
    // Ось без заметного движения коэффициента не получает (иначе отношение двух шумов).
    let minimum = settings.axis_gain_min_gyro_energy_px2;
    AxisGains {
        x: (energy_x > minimum).then(|| cross_x / energy_x),
        y: (energy_y > minimum).then(|| cross_y / energy_y),
    }
}

/// Разброс плиток против размера движения: параллакс растит разброс вместе с движением.
fn scatter_vs_motion(adjacent: &[&PairRecord], settings: &MeasureSettings) -> ScatterVsMotion {
    let mut points: Vec<(f64, f64)> = adjacent
        .iter()
        .filter_map(|pair| {
            let motion = pair.gyro_measure()?.one_band.at(Probe::Center).norm();
            Some((motion, pair.tile_scatter_px?))
        })
        .collect();
    if points.len() < settings.scatter_min_pairs {
        return ScatterVsMotion {
            low_motion_p50: None,
            high_motion_p50: None,
            slope: None,
        };
    }
    points.sort_by(|left, right| left.0.total_cmp(&right.0));
    let third = points.len() / 3;
    let scatter_of = |part: &[(f64, f64)]| median(&part.iter().map(|point| point.1).collect::<Vec<_>>());
    let count = points.len() as f64;
    let (mean_motion, mean_scatter) = (
        points.iter().map(|point| point.0).sum::<f64>() / count,
        points.iter().map(|point| point.1).sum::<f64>() / count,
    );
    let variance: f64 = points.iter().map(|point| (point.0 - mean_motion).powi(2)).sum();
    let covariance: f64 = points
        .iter()
        .map(|point| (point.0 - mean_motion) * (point.1 - mean_scatter))
        .sum();
    ScatterVsMotion {
        low_motion_p50: scatter_of(&points[..third]),
        high_motion_p50: scatter_of(&points[points.len() - third..]),
        slope: (variance > 0.0).then(|| covariance / variance),
    }
}

#[cfg(test)]
#[path = "series_summary_tests.rs"]
mod series_summary_tests;
