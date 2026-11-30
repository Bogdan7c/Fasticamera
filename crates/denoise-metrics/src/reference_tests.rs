use super::*;
use crate::plane::CfaLayout;
use crate::synthetic::{SyntheticScene, reference_from};

const WIDTH: usize = 128;
const HEIGHT: usize = 96;

/// СКО ошибки среднего эталона относительно чистой сцены по яркости, по всем квадратам.
fn mean_error_rms(scene: &SyntheticScene, reference: &CleanReference) -> f64 {
    let clean_luma = scene.mosaic(scene.clean.clone()).to_quads();
    let errors = clean_luma.luma().iter().zip(reference.mean_quads().luma());
    let sum_squares: f64 = errors.map(|(clean, mean)| f64::from(mean - clean).powi(2)).sum();
    (sum_squares / clean_luma.luma().len() as f64).sqrt()
}

#[test]
fn reference_noise_shrinks_by_square_root_of_frame_count() {
    let scene = SyntheticScene::new(WIDTH, HEIGHT, CfaLayout::Rggb);
    let few = reference_from(&scene.series(4, 11));
    let many = reference_from(&scene.series(16, 12));
    let ratio = mean_error_rms(&scene, &few) / mean_error_rms(&scene, &many);
    // Ожидание √(16/4) = 2. На 3072 квадратах относительная ошибка оценки СКО ≈ 1/√(2·3072) ≈ 1,3 %
    // у каждой оценки; допуск 8 % — с большим запасом на неравномерность шума по кадру.
    assert!((ratio - 2.0).abs() < 0.16, "ratio = {ratio}");
}

#[test]
fn estimated_reference_variance_matches_actual_error_of_the_mean() {
    let scene = SyntheticScene::new(WIDTH, HEIGHT, CfaLayout::Rggb);
    let reference = reference_from(&scene.series(16, 21));
    let estimated: f64 = reference
        .variance_of_mean_quads()
        .luma()
        .iter()
        .map(|&v| f64::from(v))
        .sum::<f64>()
        / (WIDTH * HEIGHT / 4) as f64;
    let actual = mean_error_rms(&scene, &reference).powi(2);
    // Оценка по 15 степеням свободы усреднена по 3072 квадратам: допуск 10 %.
    assert!(
        (estimated / actual - 1.0).abs() < 0.10,
        "estimated {estimated}, actual {actual}"
    );
    assert_eq!(reference.frame_count(), 16);
}

#[test]
fn builder_rejects_mismatched_frames_and_keeps_state() {
    let small = SyntheticScene::new(8, 8, CfaLayout::Rggb);
    let other_layout = SyntheticScene::new(8, 8, CfaLayout::Bggr);
    let other_size = SyntheticScene::new(16, 8, CfaLayout::Rggb);
    let mut builder = ReferenceBuilder::new();
    builder.add_frame(&small.mosaic(small.clean.clone())).unwrap();
    assert!(matches!(
        builder.add_frame(&other_size.mosaic(other_size.clean.clone())),
        Err(MetricsError::DimensionsMismatch { .. })
    ));
    assert!(matches!(
        builder.add_frame(&other_layout.mosaic(other_layout.clean.clone())),
        Err(MetricsError::LayoutMismatch { .. })
    ));
    assert_eq!(
        builder.frame_count(),
        1,
        "отвергнутые кадры не должны попадать в среднее"
    );
}

#[test]
fn empty_and_single_frame_references_are_distinct_errors() {
    assert!(matches!(
        ReferenceBuilder::new().finish(),
        Err(MetricsError::EmptyReference)
    ));
    let scene = SyntheticScene::new(8, 8, CfaLayout::Rggb);
    let mut builder = ReferenceBuilder::new();
    builder.add_frame(&scene.mosaic(scene.clean.clone())).unwrap();
    assert!(matches!(
        builder.finish(),
        Err(MetricsError::TooFewReferenceFrames { frames: 1 })
    ));
}
