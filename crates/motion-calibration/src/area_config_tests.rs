use camera_motion::MotionConfig;

use super::*;

#[test]
fn full_frames_keep_the_module_defaults() {
    let defaults = MotionConfig::default().image;
    for (width, height) in [(4096, 3072), (4000, 3000), (2304, 1728)] {
        assert_eq!(
            fit_image_config(&defaults, width, height),
            Some(defaults),
            "{width}×{height}"
        );
    }
}

#[test]
fn a_512_crop_gets_a_smaller_pyramid_and_grid_that_actually_fit() {
    let defaults = MotionConfig::default().image;
    let fitted = fit_image_config(&defaults, 512, 512).unwrap();
    assert!(fitted.levels < defaults.levels && fitted.levels >= 3, "{fitted:?}");
    assert!(fitted.tile_columns <= defaults.tile_columns && fitted.tile_rows <= defaults.tile_rows);
    assert!((256u32 >> (fitted.levels - 1)) / fitted.tile_columns >= 5);
    assert!((256u32 >> (fitted.levels - 1)) / fitted.tile_rows >= 5);
    assert!(fitted.finest_level < fitted.levels);
}

#[test]
fn a_tiny_window_is_refused_instead_of_silently_broken() {
    assert_eq!(fit_image_config(&MotionConfig::default().image, 16, 16), None);
}
