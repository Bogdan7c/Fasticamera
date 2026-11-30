use super::*;
use crate::plane::CfaLayout;
use crate::synthetic::{SyntheticScene, expected_luma_noise_rms, reference_from};

const FRAME_COUNT: usize = 8;

fn scene_and_reference() -> (SyntheticScene, CleanReference) {
    let scene = SyntheticScene::new(192, 128, CfaLayout::Rggb);
    let reference = reference_from(&scene.series(16, 3));
    (scene, reference)
}

fn report(scene: &SyntheticScene, reference: &CleanReference, frames: &[MosaicPlane]) -> FlickerReport {
    let mut accumulator = FlickerAccumulator::new(reference, &ZoneThresholds::default()).unwrap();
    for frame in frames {
        accumulator.add_frame(frame).unwrap();
    }
    let _ = scene;
    accumulator.finish().unwrap()
}

/// Серия, где яркость кадра чередуется ±5 % (лампа или адаптивный шумодав «дышит»).
fn pulsing_series(scene: &SyntheticScene, base: &[MosaicPlane]) -> Vec<MosaicPlane> {
    base.iter()
        .enumerate()
        .map(|(index, frame)| {
            let gain = if index % 2 == 0 { 1.05 } else { 0.95 };
            scene.mosaic(frame.samples().iter().map(|sample| sample * gain).collect())
        })
        .collect()
}

fn zone_flicker(report: &FlickerReport, zone: Zone) -> ZoneFlicker {
    *report.zone(zone).as_value().expect("зона должна быть измерена")
}

#[test]
fn static_scene_flicker_equals_sqrt_two_times_noise() {
    let (scene, reference) = scene_and_reference();
    let frames = scene.series(FRAME_COUNT, 77);
    let steady = report(&scene, &reference, &frames);
    let zone_map = ZoneMap::from_reference_luma(reference.mean_quads().luma(), &ZoneThresholds::default()).unwrap();
    let expected = expected_luma_noise_rms(&scene, &zone_map, Zone::Midtones) * std::f64::consts::SQRT_2;
    let measured = zone_flicker(&steady, Zone::Midtones).luma_rms_change;
    // Разность двух независимых кадров: σ·√2; 7 пар × ≥1500 квадратов — допуск 6 %.
    assert!((measured / expected - 1.0).abs() < 0.06, "{measured} против {expected}");
    assert_eq!(steady.frame_pairs, FRAME_COUNT - 1);
}

#[test]
fn pulsing_brightness_gives_more_flicker_than_static_frames() {
    let (scene, reference) = scene_and_reference();
    let frames = scene.series(FRAME_COUNT, 77);
    let steady = report(&scene, &reference, &frames);
    let pulsing = report(&scene, &reference, &pulsing_series(&scene, &frames));
    for zone in [Zone::Midtones, Zone::Highlights] {
        let (calm, flicker) = (zone_flicker(&steady, zone), zone_flicker(&pulsing, zone));
        assert!(
            flicker.luma_common_mode_rms > 10.0 * calm.luma_common_mode_rms,
            "{zone:?}"
        );
        assert!(flicker.luma_rms_change > 1.3 * calm.luma_rms_change, "{zone:?}");
    }
    // Шумодав, успокоивший мерцание, даёт долю меньше единицы; раскачавший — больше.
    let calmed = steady.luma_change_ratio(&pulsing, Zone::Highlights);
    let worsened = pulsing.luma_change_ratio(&steady, Zone::Highlights);
    assert!(*calmed.as_value().unwrap() < 0.5);
    assert!(*worsened.as_value().unwrap() > 2.0);
}

#[test]
fn too_few_frames_and_wrong_shape_are_errors() {
    let (scene, reference) = scene_and_reference();
    let frame = scene.series(1, 5).remove(0);
    let mut accumulator = FlickerAccumulator::new(&reference, &ZoneThresholds::default()).unwrap();
    accumulator.add_frame(&frame).unwrap();
    assert_eq!(
        accumulator.finish().err(),
        Some(MetricsError::TooFewFlickerFrames { frames: 1 })
    );
    let empty = FlickerAccumulator::new(&reference, &ZoneThresholds::default()).unwrap();
    assert_eq!(
        empty.finish().err(),
        Some(MetricsError::TooFewFlickerFrames { frames: 0 })
    );

    let other = SyntheticScene::new(8, 8, CfaLayout::Rggb);
    let mut accumulator = FlickerAccumulator::new(&reference, &ZoneThresholds::default()).unwrap();
    assert!(matches!(
        accumulator.add_frame(&other.mosaic(other.clean.clone())),
        Err(MetricsError::DimensionsMismatch { .. })
    ));
}
