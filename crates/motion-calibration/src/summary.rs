//! Сводка по всем сериям: что можно сказать про камеру в целом (постоянен ли сдвиг часов, насколько
//! стабилизация гасит дрожь, сходятся ли оси) и дно оценки по ISO.

use crate::axes_fit::AxesVerdict;
use crate::clock_scan::ClockScanResult;
use crate::report::{AxesResult, CameraSummary, FloorRow, MotionClass, SeriesReport, StabilizationAbsorbed, Summary};
use crate::stats::median;

/// Строит сводку по отчётам серий.
pub fn summarize(series: &[SeriesReport]) -> Summary {
    let mut cameras: Vec<String> = series.iter().map(|report| report.camera.clone()).collect();
    cameras.sort();
    cameras.dedup();
    Summary {
        cameras: cameras.iter().map(|camera| camera_summary(camera, series)).collect(),
        floor_by_iso: floor_rows(series),
        series_total: series.len(),
        adjacent_pairs_total: series.iter().map(|report| report.pairs.adjacent).sum(),
    }
}

fn camera_summary(camera: &str, all: &[SeriesReport]) -> CameraSummary {
    let own: Vec<&SeriesReport> = all.iter().filter(|report| report.camera == camera).collect();
    // Часы меряются честно только там, где стабилизация не двигает картинку «не по гироскопу».
    let clock_estimates_ms: Vec<f64> = own
        .iter()
        .filter(|report| !report.clock.stabilization_interferes)
        .filter_map(|report| clock_estimate_for_summary(&report.clock.scan))
        .collect();
    let spread = match (
        clock_estimates_ms.iter().copied().reduce(f64::min),
        clock_estimates_ms.iter().copied().reduce(f64::max),
    ) {
        (Some(low), Some(high)) => Some(high - low),
        _ => None,
    };
    let absorbed: Vec<f64> = own
        .iter()
        .filter_map(|report| match report.stabilization_absorbed {
            StabilizationAbsorbed::Measured { fraction, .. } => Some(fraction),
            StabilizationAbsorbed::NotMeasured { .. } => None,
        })
        .collect();
    let focal_ratios: Vec<f64> = own
        .iter()
        .filter_map(|report| focal_ratio_for_summary(&report.axes))
        .collect();
    CameraSummary {
        camera: camera.to_owned(),
        series: own.len(),
        clock_median_ms: median(&clock_estimates_ms),
        clock_spread_ms: spread,
        clock_estimates_ms,
        stabilization_absorbed_median: median(&absorbed),
        focal_ratio_median: median(&focal_ratios),
        axes_mismatch_series: own
            .iter()
            .filter(
                |report| matches!(&report.axes, AxesResult::Fitted(fit) if fit.verdict == AxesVerdict::AxesMismatch),
            )
            .map(|report| report.series_id.clone())
            .collect(),
    }
}

/// Оценка часов серии, годная для сводки по камере: минимум на краю перебора — не оценка (настоящий
/// сдвиг может лежать за диапазоном), такая серия в медиану и разброс не идёт.
fn clock_estimate_for_summary(scan: &ClockScanResult) -> Option<f64> {
    match scan {
        ClockScanResult::Estimated {
            best_offset_ms,
            at_range_edge: false,
            ..
        } => Some(*best_offset_ms),
        ClockScanResult::Estimated {
            at_range_edge: true, ..
        }
        | ClockScanResult::NotEstimated { .. } => None,
    }
}

/// Фокус серии, годный для сводки: при «оси не совпадают» масштаб неверной матрицы смысла не имеет.
fn focal_ratio_for_summary(axes: &AxesResult) -> Option<f64> {
    match axes {
        AxesResult::Fitted(fit) if fit.verdict != AxesVerdict::AxesMismatch => Some(fit.focal_ratio),
        AxesResult::Fitted(_) | AxesResult::NotFitted(_) => None,
    }
}

/// Серии на штативе (класс «покой»): сдвиг по картинке должен быть ≈ 0; по ISO.
fn floor_rows(series: &[SeriesReport]) -> Vec<FloorRow> {
    let mut rows: Vec<FloorRow> = series
        .iter()
        .filter(|report| report.motion_class == MotionClass::Still)
        .map(|report| FloorRow {
            camera: report.camera.clone(),
            iso: report.iso,
            series_id: report.series_id.clone(),
            image_shift_p50_px: report.image_shift.p50,
            image_shift_p90_px: report.image_shift.p90,
        })
        .collect();
    rows.sort_by(|left, right| {
        (&left.camera, left.iso, &left.series_id).cmp(&(&right.camera, right.iso, &right.series_id))
    });
    rows
}

#[cfg(test)]
#[path = "summary_tests.rs"]
mod summary_tests;
