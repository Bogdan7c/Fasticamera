//! Правила допуска и честность заявленного остатка: проверяются на заданных исходах плиток, без картинок.

use super::*;
use crate::config::MotionConfig;
use crate::image_align::TextureMissingIn;
use crate::image_align::alignment::UnstableTile;
use crate::image_align::global_fit::{CorrectionModel, PixelCorrection};
use crate::image_align::normal_equations::CorrectionUncertainty;

fn measurement(column: u32, row: u32, outcome: MeasurementOutcome) -> TileMeasurement {
    TileMeasurement::without_measurement(
        TileCell { column, row },
        BufferPoint::new(f64::from(column), f64::from(row)),
        outcome,
    )
}

fn measured() -> MeasurementOutcome {
    MeasurementOutcome::Measured {
        offset: (0.0, 0.0),
        confidence: 1.0,
    }
}

fn config(min_share: f64, min_affine_inliers: u32) -> ImageAlignConfig {
    ImageAlignConfig {
        min_inlier_share: min_share,
        min_affine_inliers,
        ..MotionConfig::default().image
    }
}

#[test]
fn diverged_tiles_stay_in_the_denominator_but_tiles_left_the_frame_do_not() {
    // 6 измерены, 4 разошлись (движущийся предмет), 10 ушли за край (быстрая панорама), 4 без фактуры.
    let mut tiles = Vec::new();
    tiles.extend((0..6).map(|i| measurement(i, 0, measured())));
    tiles.extend((0..4).map(|i| measurement(i, 1, MeasurementOutcome::Unstable(UnstableTile::Diverged))));
    tiles.extend((0..10).map(|i| measurement(i, 2, MeasurementOutcome::LeftTheFrame)));
    tiles.extend((0..4).map(|i| measurement(i, 3, MeasurementOutcome::NoTexture(TextureMissingIn::Target))));

    // Знаменатель 6 + 4 = 10: доля 0,6 требует 6 согласных. Если бы разошедшиеся выпадали, хватило бы 4.
    assert_eq!(required_inliers(&tiles, &config(0.6, 4)), 6);
    // Ушедшие за край в знаменатель не входят: при доле 1,0 ждём ровно 10, а не 20.
    assert_eq!(required_inliers(&tiles, &config(1.0, 4)), 10);
}

#[test]
fn minimum_inliers_for_the_model_floors_the_share_rule() {
    let tiles: Vec<TileMeasurement> = (0..8).map(|i| measurement(i, 0, measured())).collect();
    // Доля 0,25 от 8 = 2, но аффинной поправке нужно не меньше 6.
    assert_eq!(required_inliers(&tiles, &config(0.25, 6)), 6);
    // Нелепо малый минимум больше не «читается как 4» молча — его отвергает проверка настроек.
    assert!(config(0.25, 1).validate().is_err());
}

#[test]
fn inliers_confined_to_one_row_or_one_column_are_rejected() {
    let cell = |column, row| TileCell { column, row };
    assert!(!cells_span_both_axes(&[cell(0, 1), cell(1, 1), cell(2, 1), cell(3, 1)]));
    assert!(!cells_span_both_axes(&[cell(2, 0), cell(2, 1), cell(2, 2)]));
    assert!(cells_span_both_axes(&[cell(0, 0), cell(1, 1)]));
}

fn fit_with_residuals(residuals_px: &[f64], model: CorrectionModel) -> RobustFit {
    let frame = FrameNormalization {
        center: BufferPoint::new(0.0, 0.0),
        half_extent_px: 1.0,
    };
    RobustFit {
        correction: PixelCorrection::IDENTITY,
        model,
        residuals_px: residuals_px.to_vec(),
        is_inlier: vec![true; residuals_px.len()],
        uncertainty: CorrectionUncertainty::new(&[], &[], model, frame, 0.05),
    }
}

#[test]
fn exact_fit_through_the_minimum_points_cannot_claim_zero_error() {
    // Ровно 3 согласных у аффинной: остаток 0, но степеней свободы нет — остаётся шумовой пол.
    let fit = fit_with_residuals(&[0.0, 0.0, 0.0], CorrectionModel::Affine);
    assert_eq!(honest_residual(&fit, 0.05), 0.05);
}

#[test]
fn residual_is_corrected_for_the_fitted_parameters() {
    // 6 плиток по 0,2 px, аффинная (3 «съеденных» точки): √(6·0,04 / (6−3)) = √0,08 ≈ 0,283.
    let affine = fit_with_residuals(&[0.2; 6], CorrectionModel::Affine);
    assert!((honest_residual(&affine, 0.05) - 0.08_f64.sqrt()).abs() < 1e-12);
    // Гомография съедает 4 точки: √(6·0,04 / (6−4)) = √0,12 — те же остатки, но больше параметров.
    let perspective = fit_with_residuals(&[0.2; 6], CorrectionModel::Perspective);
    assert!((honest_residual(&perspective, 0.05) - (6.0_f64 * 0.04 / 2.0).sqrt()).abs() < 1e-12);
    // Малый честный остаток не опускается ниже пола.
    let tiny = fit_with_residuals(&[0.001; 10], CorrectionModel::Affine);
    assert_eq!(honest_residual(&tiny, 0.05), 0.05);
}
