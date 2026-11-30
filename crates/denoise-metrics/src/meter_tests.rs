use super::*;
use crate::measurement::Unavailable;
use crate::measures::ZoneMeasures;
use crate::plane::{CfaChannel, CfaLayout};
use crate::settings::QuadRadius;
use crate::synthetic::{
    SyntheticScene, TestRng, blur_each_cfa_plane, expected_luma_noise_rms, mean_mosaic, reference_from,
};
use crate::zones::ZoneThresholds;

const WIDTH: usize = 192;
const HEIGHT: usize = 128;
const REFERENCE_FRAMES: usize = 32;

struct Lab {
    scene: SyntheticScene,
    reference_frames: Vec<MosaicPlane>,
    reference: CleanReference,
}

fn lab() -> Lab {
    let scene = SyntheticScene::new(WIDTH, HEIGHT, CfaLayout::Rggb);
    let reference_frames = scene.series(REFERENCE_FRAMES, 100);
    let reference = reference_from(&reference_frames);
    Lab {
        scene,
        reference_frames,
        reference,
    }
}

fn zone_of(measures: &FrameMeasures, zone: Zone) -> ZoneMeasures {
    match measures.zone(zone) {
        Measurement::Value(zone_measures) => *zone_measures,
        Measurement::Unavailable(reason) => panic!("зона {zone:?} недоступна: {reason:?}"),
    }
}

fn value(measurement: Measurement<f64>) -> f64 {
    *measurement.as_value().expect("мера должна быть вычислена")
}

/// Два независимых кадра сцены: «до» и неподвижный «после-кандидат».
fn independent_pair(lab: &Lab) -> (MosaicPlane, MosaicPlane) {
    let mut rng = TestRng::new(555);
    (lab.scene.noisy_frame(&mut rng), lab.scene.noisy_frame(&mut rng))
}

fn colored_blotch(lab: &Lab, frame: &MosaicPlane, amplitude: f32) -> MosaicPlane {
    // Пятно без изменения яркости: R и B растут на a, G падает на a: (R+2G+B)/4 не меняется,
    // а R−G и B−G растут на 2a. Период 160 отсчётов = 80 квадратов — заметно больше окна пятна.
    let mut samples = frame.samples().to_vec();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let wave =
                (std::f32::consts::TAU * x as f32 / 160.0).sin() * (std::f32::consts::TAU * y as f32 / 160.0).cos();
            let sign = match lab.scene.layout.channel_at(x % 2, y % 2) {
                CfaChannel::Green => -1.0,
                _ => 1.0,
            };
            samples[y * WIDTH + x] += sign * amplitude * wave;
        }
    }
    lab.scene.mosaic(samples)
}

fn with_shadow_offset(lab: &Lab, frame: &MosaicPlane, offset: f32) -> MosaicPlane {
    let clean_luma = lab.scene.mosaic(lab.scene.clean.clone()).to_quads();
    let mut samples = frame.samples().to_vec();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let quad = (y / 2) * (WIDTH / 2) + x / 2;
            if clean_luma.luma()[quad] < ZoneThresholds::default().shadows_upper {
                samples[y * WIDTH + x] += offset;
            }
        }
    }
    lab.scene.mosaic(samples)
}

#[test]
fn every_zone_of_the_synthetic_scene_has_samples() {
    let lab = lab();
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, after) = independent_pair(&lab);
    let measures = meter.measure(&before, &after).unwrap();
    for zone in Zone::ALL {
        let zone_measures = zone_of(&measures, zone);
        assert!(zone_measures.quad_count > 100, "{zone:?}: {}", zone_measures.quad_count);
        assert_eq!(zone_measures.quad_count, meter.zone_map().quad_count(zone));
    }
}

#[test]
fn unprocessed_frame_keeps_noise_texture_and_mean() {
    let lab = lab();
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, after) = independent_pair(&lab);
    let measures = meter.measure(&before, &after).unwrap();
    for zone in [Zone::Midtones, Zone::Highlights] {
        let zone_measures = zone_of(&measures, zone);
        let expected_noise = expected_luma_noise_rms(&lab.scene, meter.zone_map(), zone);
        // Дисперсия по ≥1500 квадратам даёт ошибку СКО ≈ 1/√(2·1500) ≈ 2 %; допуск 8 %.
        assert!(
            (zone_measures.luma_noise.after_rms / expected_noise - 1.0).abs() < 0.08,
            "{zone:?}: измерено {}, ожидалось {expected_noise}",
            zone_measures.luma_noise.after_rms
        );
        // Два независимых кадра с одним шумом: «осталось» ≈ 1.
        assert!((value(zone_measures.luma_noise.remaining_share) - 1.0).abs() < 0.06);
        assert!((value(zone_measures.texture_retention) - 1.0).abs() < 0.03, "{zone:?}");
        assert!(zone_measures.reference_texture_noise_share > 0.0);
        assert!(zone_measures.mean_shift.luma.absolute.abs() < 5.0e-4);
        // Шум эталона вычтен и сообщён: сырое СКО больше скорректированного.
        assert!(zone_measures.luma_noise.reference_noise_rms > 0.0);
        assert!(zone_measures.luma_noise.raw_after_rms > zone_measures.luma_noise.after_rms);
    }
}

#[test]
fn strong_blur_lowers_noise_and_texture_together() {
    // Фактура: на сцене с деталями сильное размытие стирает мелкие детали эталона.
    let lab = lab();
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, _) = independent_pair(&lab);
    let blurred = lab.scene.mosaic(blur_each_cfa_plane(&before, 2));
    let detailed = zone_of(&meter.measure(&before, &blurred).unwrap(), Zone::Midtones);
    assert!(value(detailed.texture_retention) < 0.5, "{detailed:?}");

    // Шум: на сцене без деталей потеря фактуры не примешивается, и размытие 5×5 даёт заметное
    // падение остаточного шума (ожидание ≈ 1/5 по яркости, берём с запасом 0,5).
    let flat_scene = SyntheticScene::flat(WIDTH, HEIGHT, CfaLayout::Rggb);
    let flat_reference = reference_from(&flat_scene.series(REFERENCE_FRAMES, 101));
    let flat_meter = FrameMeter::new(&flat_reference, MeasureSettings::default()).unwrap();
    let mut rng = TestRng::new(9);
    let flat_before = flat_scene.noisy_frame(&mut rng);
    let flat_blurred = flat_scene.mosaic(blur_each_cfa_plane(&flat_before, 2));
    let flat = zone_of(
        &flat_meter.measure(&flat_before, &flat_blurred).unwrap(),
        Zone::Midtones,
    );
    assert!(value(flat.luma_noise.remaining_share) < 0.5, "{flat:?}");
    assert!(value(flat.color_noise.remaining_share) < 0.5, "{flat:?}");
}

#[test]
fn shadow_brightness_shift_is_caught_without_touching_other_measures() {
    let lab = lab();
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, after) = independent_pair(&lab);
    let shifted = with_shadow_offset(&lab, &after, 0.004);
    let honest = zone_of(&meter.measure(&before, &after).unwrap(), Zone::Shadows);
    let darkened = zone_of(&meter.measure(&before, &shifted).unwrap(), Zone::Shadows);

    let shift_difference = darkened.mean_shift.luma.absolute - honest.mean_shift.luma.absolute;
    assert!((shift_difference - 0.004).abs() < 0.0006, "сдвиг {shift_difference}");
    assert!(value(darkened.mean_shift.luma.relative_to_zone_mean) > 0.1);
    // Остальные меры «не заметили» сдвига: константа не меняет ни шум, ни фактуру, ни цвет.
    assert!((darkened.luma_noise.after_rms / honest.luma_noise.after_rms - 1.0).abs() < 0.01);
    // Допуск 0,05: ступенька смещения на краю зоны теней сама даёт небольшой «край» в hp, а детали
    // в тенях слабые (энергия мала) — но фактура не стёрта, retention остаётся ≈ 0,95.
    assert!(
        (value(darkened.texture_retention) - value(honest.texture_retention)).abs() < 0.05,
        "{} против {}",
        value(darkened.texture_retention),
        value(honest.texture_retention)
    );
    assert!((darkened.mean_shift.red_minus_green.absolute - honest.mean_shift.red_minus_green.absolute).abs() < 1.0e-6);
}

#[test]
fn low_frequency_color_blotches_are_caught_only_by_the_blotch_measure() {
    let lab = lab();
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, after) = independent_pair(&lab);
    let amplitude = 0.01;
    let spotted = colored_blotch(&lab, &after, amplitude);
    let clean_result = zone_of(&meter.measure(&before, &after).unwrap(), Zone::Highlights);
    let spotted_result = zone_of(&meter.measure(&before, &spotted).unwrap(), Zone::Highlights);

    let clean_blotches = *clean_result.color_blotches.as_value().expect("ровные участки есть");
    let spotted_blotches = *spotted_result.color_blotches.as_value().unwrap();
    // R−G и B−G поднимаются на 2a = 0,02 с множителем волны (СКО волны sin·cos ≈ 0,5): ожидаем
    // порядка 0,01 против шумового пола ≈ σ/17 (окно 17×17) на порядок ниже.
    assert!(spotted_blotches.after_rms > 0.004, "{spotted_blotches:?}");
    assert!(spotted_blotches.after_rms > 4.0 * clean_blotches.after_rms);
    // Яркость, фактура и яркостный шум пятно не затронуло.
    assert!((spotted_result.luma_noise.after_rms / clean_result.luma_noise.after_rms - 1.0).abs() < 0.01);
    assert!((value(spotted_result.texture_retention) - value(clean_result.texture_retention)).abs() < 0.01);
    assert!((spotted_result.mean_shift.luma.absolute - clean_result.mean_shift.luma.absolute).abs() < 1e-5);
}

#[test]
fn perfect_denoise_leaves_zero_noise_without_nan_and_full_texture() {
    let lab = lab();
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, _) = independent_pair(&lab);
    let perfect = lab.scene.mosaic(mean_mosaic(&lab.reference_frames));
    let midtones = zone_of(&meter.measure(&before, &perfect).unwrap(), Zone::Midtones);
    // Кадр равен эталону: сырой остаток ≈ 0, вычитание шума эталона не уводит в минус и NaN.
    assert!(midtones.luma_noise.raw_after_rms < 1.0e-5);
    assert_eq!(midtones.luma_noise.after_rms, 0.0);
    assert_eq!(midtones.luma_noise.remaining_share, Measurement::Value(0.0));
    // Кадр, совпавший с эталоном, фактуру не теряет (≥ 1: в нём есть и шум эталона).
    assert!(value(midtones.texture_retention) > 0.99, "{midtones:?}");
}

#[test]
fn zone_without_samples_is_an_explicit_outcome() {
    let lab = lab();
    let settings = MeasureSettings {
        // Граница глубоких теней ниже любого значения сцены: зона пуста.
        zone_thresholds: ZoneThresholds {
            deep_shadows_upper: -1.0,
            ..ZoneThresholds::default()
        },
        ..MeasureSettings::default()
    };
    let meter = FrameMeter::new(&lab.reference, settings).unwrap();
    let (before, after) = independent_pair(&lab);
    let measures = meter.measure(&before, &after).unwrap();
    assert_eq!(
        *measures.zone(Zone::DeepShadows),
        Measurement::Unavailable(Unavailable::NoSamples)
    );
    assert!(measures.zone(Zone::Shadows).as_value().is_some());
}

#[test]
fn bad_settings_and_mismatched_frames_are_distinct_errors() {
    let lab = lab();
    let zero_radius = MeasureSettings {
        texture_radius: QuadRadius(0),
        ..MeasureSettings::default()
    };
    assert_eq!(
        FrameMeter::new(&lab.reference, zero_radius).err(),
        Some(MetricsError::InvalidRadius {
            setting: "texture_radius"
        })
    );
    let meter = FrameMeter::new(&lab.reference, MeasureSettings::default()).unwrap();
    let (before, _) = independent_pair(&lab);
    let other_layout = SyntheticScene::new(WIDTH, HEIGHT, CfaLayout::Bggr);
    let wrong = other_layout.mosaic(other_layout.clean.clone());
    assert!(matches!(
        meter.measure(&before, &wrong),
        Err(MetricsError::LayoutMismatch { .. })
    ));
    let small = SyntheticScene::new(8, 8, CfaLayout::Rggb);
    let tiny = small.mosaic(small.clean.clone());
    assert!(matches!(
        meter.measure(&tiny, &before),
        Err(MetricsError::DimensionsMismatch { .. })
    ));
}

/// Замер скорости на кадре 12 Мп: `cargo test --release -p denoise-metrics -- --ignored --nocapture`.
#[test]
#[ignore = "бенч скорости: запускать в release вручную"]
fn speed_bench_12_megapixel_frame() {
    use std::time::Instant;
    let scene = SyntheticScene::new(4096, 3072, CfaLayout::Rggb);
    let mut rng = TestRng::new(1);
    let frames: Vec<MosaicPlane> = (0..4).map(|_| scene.noisy_frame(&mut rng)).collect();
    let (before, after) = (scene.noisy_frame(&mut rng), scene.noisy_frame(&mut rng));

    let started = Instant::now();
    let reference = reference_from(&frames);
    let reference_time = started.elapsed();
    let started = Instant::now();
    let meter = FrameMeter::new(&reference, MeasureSettings::default()).unwrap();
    let meter_time = started.elapsed();
    let started = Instant::now();
    let measures = meter.measure(&before, &after).unwrap();
    let measure_time = started.elapsed();
    println!("12 Мп: эталон из 4 кадров {reference_time:?}, FrameMeter::new {meter_time:?}, measure {measure_time:?}");
    assert!(measures.zone(Zone::Midtones).as_value().is_some());
}
