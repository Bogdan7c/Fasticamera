//! Проверка настроек: каждое нелепое значение — своя ошибка с именем настройки, умолчания годны.

use std::time::Duration;

use super::*;

/// Правка настроек совмещения для одного случая проверки.
type ConfigEdit = fn(&mut ImageAlignConfig);

fn defaults() -> MotionConfig {
    MotionConfig::default()
}

/// Ошибка совмещения по картинке для умолчаний, изменённых `edit`.
fn image_error(edit: impl FnOnce(&mut ImageAlignConfig)) -> Result<(), ImageAlignConfigError> {
    let mut config = defaults().image;
    edit(&mut config);
    config.validate()
}

#[test]
fn defaults_are_valid() {
    assert_eq!(defaults().validate(), Ok(()));
}

#[test]
fn zero_iterations_and_coarse_grid_are_rejected() {
    assert_eq!(
        image_error(|config| config.max_iterations_per_level = 0),
        Err(ImageAlignConfigError::NoIterations)
    );
    assert_eq!(
        image_error(|config| config.tile_rows = 1),
        Err(ImageAlignConfigError::TileGridTooCoarse { columns: 6, rows: 1 })
    );
    assert_eq!(
        image_error(|config| config.tile_columns = 1),
        Err(ImageAlignConfigError::TileGridTooCoarse { columns: 1, rows: 4 })
    );
    assert_eq!(
        image_error(|config| config.finest_level = 6),
        Err(ImageAlignConfigError::FinestLevelOutsidePyramid {
            finest_level: 6,
            levels: 6
        })
    );
}

#[test]
fn non_positive_or_non_finite_thresholds_name_the_setting() {
    let cases: [(ConfigEdit, PositiveImageSetting); 6] = [
        (
            |config| config.min_tile_information = 0.0,
            PositiveImageSetting::MinTileInformation,
        ),
        (
            |config| config.min_tile_information = -5.0,
            PositiveImageSetting::MinTileInformation,
        ),
        (
            |config| config.convergence_px = f64::NAN,
            PositiveImageSetting::ConvergencePx,
        ),
        (
            |config| config.outlier_threshold_px = 0.0,
            PositiveImageSetting::OutlierThresholdPx,
        ),
        (
            |config| config.perspective_significance_ratio = f64::INFINITY,
            PositiveImageSetting::PerspectiveSignificanceRatio,
        ),
        (
            |config| config.residual_noise_floor_px = 0.0,
            PositiveImageSetting::ResidualNoiseFloorPx,
        ),
    ];
    for (edit, setting) in cases {
        assert_eq!(image_error(edit), Err(ImageAlignConfigError::NotPositive { setting }));
    }
}

#[test]
fn inlier_rules_without_degrees_of_freedom_are_rejected() {
    assert_eq!(
        image_error(|config| config.min_affine_inliers = 3),
        Err(ImageAlignConfigError::TooFewAffineInliers { configured: 3 })
    );
    assert_eq!(
        image_error(|config| config.min_perspective_inliers = 4),
        Err(ImageAlignConfigError::TooFewPerspectiveInliers { configured: 4 })
    );
    assert_eq!(
        image_error(|config| config.min_translation_inliers = 2),
        Err(ImageAlignConfigError::TooFewTranslationInliers { configured: 2 })
    );
    assert_eq!(
        image_error(|config| config.min_inlier_share = 0.0),
        Err(ImageAlignConfigError::InlierShareOutOfRange)
    );
    assert_eq!(
        image_error(|config| config.min_inlier_share = 1.5),
        Err(ImageAlignConfigError::InlierShareOutOfRange)
    );
    assert_eq!(
        image_error(|config| config.expected_error_gain = 0.5),
        Err(ImageAlignConfigError::ExpectedErrorGainBelowOne)
    );
}

#[test]
fn gyro_and_limit_errors_are_distinct() {
    let mut config = defaults();
    config.gyro.max_gap = Duration::ZERO;
    assert_eq!(config.validate(), Err(MotionConfigError::ZeroGyroGap));

    let mut config = defaults();
    config.gyro.rolling_shutter_bands = 0;
    assert_eq!(
        config.validate(),
        Err(MotionConfigError::RollingShutterBandsOutOfRange { configured: 0 })
    );
    config.gyro.rolling_shutter_bands = MAX_ROLLING_SHUTTER_BANDS + 1;
    assert!(matches!(
        config.validate(),
        Err(MotionConfigError::RollingShutterBandsOutOfRange { .. })
    ));

    let mut config = defaults();
    config.limits.max_center_shift_px = 0.0;
    assert_eq!(config.validate(), Err(MotionConfigError::NonPositiveCenterShiftLimit));

    let mut config = defaults();
    config.limits.max_exposure_blur_px = 0.0;
    assert_eq!(config.validate(), Err(MotionConfigError::NonPositiveExposureBlurLimit));
    config.limits.max_exposure_blur_px = f64::NAN;
    assert_eq!(config.validate(), Err(MotionConfigError::NonPositiveExposureBlurLimit));

    let mut config = defaults();
    config.limits.ois_max_exposure_blur_px = 0.0;
    assert_eq!(
        config.validate(),
        Err(MotionConfigError::NonPositiveOisExposureBlurLimit)
    );

    let mut config = defaults();
    config.limits.gyro_only_with_stabilization.share_of_predicted_shift = -0.1;
    assert_eq!(
        config.validate(),
        Err(MotionConfigError::InvalidGyroOnlyError {
            rule: GyroOnlyRule::WithStabilization
        })
    );

    // Ошибка картинки дошла до общей проверки обёрнутой, а не потерялась.
    let mut config = defaults();
    config.image.max_iterations_per_level = 0;
    assert_eq!(
        config.validate(),
        Err(MotionConfigError::Image(ImageAlignConfigError::NoIterations))
    );
}
