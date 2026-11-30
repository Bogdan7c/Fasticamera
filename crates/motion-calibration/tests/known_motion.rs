//! Замер возвращает заложенное движение: сдвиг часов, фокус, остаток, долю погашенного стабилизацией,
//! покой, движущееся, пары через пропуск записи и перекос затвора. Серии настоящие (формат v1).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use camera_contract::ids::LensFacing;
use common::*;
use motion_calibration::axes_fit::AxesVerdict;
use motion_calibration::clock_scan::ClockScanResult;
use motion_calibration::pipeline::analyze_entries;
use motion_calibration::report::{AxesResult, MotionClass, SeriesReport, StabilizationAbsorbed};
use motion_calibration::series_run::RunOptions;

fn measure(label: &str, stabilization: &str, scenarios: &[Scenario]) -> Vec<SeriesReport> {
    measure_with(label, stabilization, scenarios, &small_frame_settings())
}

fn measure_with(
    label: &str,
    stabilization: &str,
    scenarios: &[Scenario],
    settings: &motion_calibration::MeasureSettings,
) -> Vec<SeriesReport> {
    let dir = TestDir::new(label);
    let entries = write_all(dir.path(), scenarios);
    let report = analyze_entries(
        dir.path(),
        &entries,
        &profile(stabilization),
        settings,
        RunOptions::default(),
        1,
    )
    .expect("замер");
    report.series
}

fn estimated_offset_ms(report: &SeriesReport) -> f64 {
    match &report.clock.scan {
        ClockScanResult::Estimated { best_offset_ms, .. } => *best_offset_ms,
        other => panic!("сдвиг часов не оценён: {other:?}"),
    }
}

#[test]
fn a_known_rotation_with_a_baked_in_clock_lag_is_measured_back() {
    let mut scenario = Scenario::new("rotation_lag3", "handheld_synthetic");
    scenario.gyro_clock_lag_nanos = 3_000_000;
    let report = measure("lag", "absent", &[scenario]).remove(0);

    // Сдвиг часов: заложено +3 мс (метка гироскопа позже настоящего времени).
    let offset = estimated_offset_ms(&report);
    assert!((offset - 3.0).abs() <= 0.5, "сдвиг часов {offset} мс, заложено 3");
    let ClockScanResult::Estimated {
        median_residual_at_best_px,
        median_residual_at_zero_px,
        ..
    } = report.clock.scan
    else {
        unreachable!()
    };
    assert!(
        median_residual_at_best_px < 0.2,
        "остаток центра при лучшей поправке {median_residual_at_best_px}"
    );
    assert!(
        median_residual_at_zero_px > 2.0 * median_residual_at_best_px,
        "без поправки остаток должен быть заметно больше: {median_residual_at_zero_px} против {median_residual_at_best_px}"
    );

    // Оси и фокус: профиль совпадает с тем, как построены кадры.
    let AxesResult::Fitted(fit) = &report.axes else {
        panic!("оси должны подгоняться: {:?}", report.axes)
    };
    assert!((fit.focal_ratio - 1.0).abs() < 0.05, "эффективный фокус {fit:?}");

    // Картинка движется (иначе всё выше ничего не доказывает).
    assert!(report.image_shift.p50.unwrap() > 1.0, "{:?}", report.image_shift);
    assert_eq!(report.pairs.adjacent, 29);
    assert_eq!(report.pairs.usable, 29);
}

#[test]
fn stabilization_that_cancels_ninety_percent_is_measured_as_ninety_percent() {
    let mut scenario = Scenario::new("stabilized", "handheld_synthetic");
    scenario.image_motion_gain = 0.1;
    let report = measure("stab", "active_unreported", &[scenario]).remove(0);
    let StabilizationAbsorbed::Measured { fraction, .. } = report.stabilization_absorbed else {
        panic!("доля должна измеряться: {:?}", report.stabilization_absorbed)
    };
    assert!((fraction - 0.9).abs() < 0.05, "погашено {fraction}, заложено 0.9");
    assert!(report.clock.stabilization_interferes);
    assert!(
        matches!(report.axes, AxesResult::NotFitted(_)),
        "оси на стабилизированной камере не сверяются"
    );
}

#[test]
fn a_tripod_series_is_still_with_a_near_zero_image_shift() {
    let mut scenario = Scenario::new("tripod", "texture_shadows");
    scenario.rotation = RotationProgram::STILL;
    let report = measure("tripod", "absent", &[scenario]).remove(0);
    assert_eq!(report.motion_class, MotionClass::Still);
    assert!(
        report.image_shift.p90.unwrap() < 0.05,
        "дно оценки {:?}",
        report.image_shift
    );
    assert_eq!(
        report.moving_block_share.p90,
        Some(0.0),
        "в неподвижной сцене ничто не движется"
    );
    assert_eq!(report.outlier_tile_share, Some(0.0));
}

#[test]
fn a_moving_patch_is_counted_as_moving_and_a_static_scene_is_not() {
    let mut with_patch = Scenario::new("patch", "handheld_synthetic");
    with_patch.rotation = RotationProgram::STILL;
    with_patch.moving_patch = Some(MovingPatch {
        left: 88,
        top: 8,
        side: 78,
        step_px: 6.0,
    });
    let mut without_patch = Scenario::new("static", "handheld_synthetic");
    without_patch.rotation = RotationProgram::STILL;
    let reports = measure_with("patch", "absent", &[with_patch, without_patch], &many_tiles_settings());
    let (patch, still) = (&reports[0], &reports[1]);
    assert!(
        patch.moving_block_share.p50.unwrap() > 0.03,
        "{:?}",
        patch.moving_block_share
    );
    assert_eq!(still.moving_block_share.p50, Some(0.0));
    assert!(
        patch.outlier_tile_share.unwrap() > still.outlier_tile_share.unwrap(),
        "заплатка должна давать плитки-выбросы: {:?} против {:?}",
        patch.outlier_tile_share,
        still.outlier_tile_share
    );
}

#[test]
fn a_pair_across_a_recording_gap_is_named_and_left_out_of_the_totals() {
    let mut scenario = Scenario::new("gap", "handheld_synthetic");
    scenario.frames = 12;
    scenario.recording_gap_after_frame = Some((5, 2));
    let report = measure("gap", "absent", &[scenario]).remove(0);
    assert_eq!(report.pairs.adjacent, 10, "11 пар минус одна через пропуск");
    assert_eq!(report.pairs.across_recording_gap.len(), 1);
    let skipped = report.pairs.across_recording_gap[0];
    assert_eq!(
        (skipped.reference_frame, skipped.target_frame, skipped.missing_frames),
        (5, 6, 2)
    );
}

#[test]
fn the_product_path_does_not_drift_from_the_image_without_a_hint() {
    let mut scenario = Scenario::new("product", "handheld_synthetic");
    scenario.gyro_clock_lag_nanos = 3_000_000;
    let report = measure("product", "absent", &[scenario]).remove(0);
    assert_eq!(report.product.gyro_refined_by_image, 29, "{:?}", report.product);
    assert!(
        report.product.center_difference_to_hinted_image.max.unwrap() < 1e-6,
        "продукт и замер делают одно совмещение от одной подсказки: {:?}",
        report.product.center_difference_to_hinted_image
    );
    // Подсказка не уводит ответ далеко от независимой оценки «с нуля»: на этой узкой камере — в пределах доли пикселя.
    assert!(
        report.product.center_difference_to_free_image.p90.unwrap() < 0.3,
        "{:?}",
        report.product.center_difference_to_free_image
    );
}

#[test]
fn rolling_shutter_skew_is_seen_in_the_image_and_eight_bands_beat_one() {
    let mut scenario = Scenario::new("skew", "handheld_synthetic");
    scenario.readout_skew = Duration::from_millis(16);
    let report = measure("skew", "absent", &[scenario]).remove(0);
    assert!(
        report.shutter.image_top_minus_bottom.p50.unwrap() > 1.0,
        "верх и низ кадра должны двигаться по-разному: {:?}",
        report.shutter.image_top_minus_bottom
    );
    assert!(
        report.shutter.banded_improvement.unwrap() > 0.5,
        "полосы должны заметно уменьшить остаток верха/низа: {:?}",
        report.shutter
    );
    assert!(
        report.shutter.residual_banded.p50.unwrap() < 0.3,
        "{:?}",
        report.shutter
    );
}

#[test]
fn images_built_with_flipped_axes_are_reported_as_an_axes_mismatch() {
    // Кадры построены для фронтальной камеры (знак по x буфера другой), профиль — задняя.
    let mut scenario = Scenario::new("front_axes", "handheld_synthetic");
    scenario.facing_used_for_images = LensFacing::Front;
    let report = measure("axes", "absent", &[scenario]).remove(0);
    let AxesResult::Fitted(fit) = &report.axes else {
        panic!("{:?}", report.axes)
    };
    assert_eq!(fit.verdict, AxesVerdict::AxesMismatch, "{fit:?}");
}

#[test]
fn a_crop_series_gives_only_the_image_floor() {
    let mut scenario = Scenario::new("crop", "texture_shadows");
    scenario.rotation = RotationProgram::STILL;
    scenario.crop_side = Some(128);
    scenario.frames = 10;
    let report = measure("crop", "absent", &[scenario]).remove(0);
    assert!(matches!(
        report.area,
        motion_calibration::series_source::AnalysedArea::Crop { .. }
    ));
    assert!(report.image_shift.p90.unwrap() < 0.05, "{:?}", report.image_shift);
    assert_eq!(report.gyro_shift.count, 0, "с вырезкой гироскоп не сверяется");
    assert!(matches!(report.clock.scan, ClockScanResult::NotEstimated { .. }));
}

#[test]
fn axes_and_focal_are_consistent_when_the_gyro_clock_is_right() {
    let report = measure("axes-ok", "absent", &[Scenario::new("axes_ok", "handheld_synthetic")]).remove(0);
    let AxesResult::Fitted(fit) = &report.axes else {
        panic!("{:?}", report.axes)
    };
    assert_eq!(fit.verdict, AxesVerdict::Consistent, "{fit:?}");
    assert!((fit.focal_ratio - 1.0).abs() < 0.02, "{fit:?}");
    assert!((fit.effective_focal_px - FOCAL_PX).abs() < 0.02 * FOCAL_PX);
}

fn ring_ratio(report: &SeriesReport, wanted: motion_calibration::tile_rings::Ring) -> f64 {
    report
        .rings
        .iter()
        .find(|ring| ring.ring == wanted)
        .and_then(|ring| ring.image_over_gyro)
        .expect("кольцо с отношением")
}

#[test]
fn barrel_distortion_shows_up_as_a_ratio_that_falls_toward_the_edge_and_a_pinhole_camera_does_not() {
    use motion_calibration::tile_rings::Ring;
    let mut barrel = Scenario::new("barrel", "handheld_synthetic");
    barrel.barrel_k = 2.0;
    let pinhole = Scenario::new("pinhole", "handheld_synthetic");
    let reports = measure_with("barrel", "absent", &[barrel, pinhole], &many_tiles_settings());
    let (barrel, pinhole) = (&reports[0], &reports[1]);
    let (center, edge) = (ring_ratio(barrel, Ring::Center), ring_ratio(barrel, Ring::Edge));
    assert!(
        center - edge > 0.03,
        "с бочкой отношение к краю должно падать: центр {center}, край {edge}"
    );
    let (pinhole_center, pinhole_edge) = (ring_ratio(pinhole, Ring::Center), ring_ratio(pinhole, Ring::Edge));
    assert!(
        (pinhole_center - pinhole_edge).abs() < 0.02 && (pinhole_center - 1.0).abs() < 0.03,
        "точечная камера: везде ≈ 1, получили {pinhole_center} и {pinhole_edge}"
    );
}

#[test]
fn a_valid_area_that_does_not_start_at_the_buffer_corner_is_measured_in_buffer_pixels() {
    // Полезная область 224×160 с началом (16, 16): ось камеры — середина буфера (128, 96), в активной области
    // это (112, 80). Окно анализа, точки замера и пирамида обязаны жить в пикселях буфера, иначе всё
    // сравнение «гироскоп / картинка» сдвинулось бы на начало области.
    const INSET: u32 = 16;
    let mut scenario = Scenario::new("inset", "handheld_synthetic");
    scenario.valid_area_inset = INSET;
    let dir = TestDir::new("inset");
    let entries = write_all(dir.path(), std::slice::from_ref(&scenario));
    let axis = [
        f64::from(WIDTH) / 2.0 - f64::from(INSET),
        f64::from(HEIGHT) / 2.0 - f64::from(INSET),
    ];
    let profile = profile_with_axis("absent", axis);

    let (facts, mut frames) =
        motion_calibration::series_source::open_series(dir.path(), &entries[0], &profile).expect("серия");
    let window = facts.frame_window();
    assert_eq!((window.origin.x, window.origin.y), (16.0, 16.0));
    assert_eq!(
        window.center(),
        facts.geometry.principal_point(),
        "середина окна = ось камеры"
    );
    let settings = small_frame_settings();
    let image_config = motion_calibration::area_config::fit_image_config(
        &settings.motion.image,
        facts.window_width,
        facts.window_height,
    )
    .expect("сетка помещается");
    let frame = frames.prepare_frame(1, &image_config).expect("кадр");
    let base = frame.pyramid.level(0).expect("уровень 0");
    assert_eq!((base.origin_in_buffer.x, base.origin_in_buffer.y), (16.0, 16.0));
    assert_eq!((base.width, base.height), (112, 80));

    // И весь замер на такой серии сходится с моделью камеры.
    let report = analyze_entries(dir.path(), &entries, &profile, &settings, RunOptions::default(), 1)
        .expect("замер")
        .series
        .remove(0);
    assert_eq!(report.pairs.usable, 29, "{:?}", report.pairs);
    assert!(report.residual.center.p50.unwrap() < 0.2, "{:?}", report.residual);
    let AxesResult::Fitted(fit) = &report.axes else {
        panic!("оси должны подгоняться: {:?}", report.axes)
    };
    assert!((fit.focal_ratio - 1.0).abs() < 0.05, "{fit:?}");
}

#[test]
fn a_broken_frame_in_one_series_marks_that_series_and_the_others_are_still_measured() {
    let good = Scenario::new("good", "handheld_synthetic");
    let mut broken = Scenario::new("broken", "handheld_synthetic");
    broken.frames = 6;
    let dir = TestDir::new("broken");
    let entries = write_all(dir.path(), &[good, broken]);
    // Обрезаем файл кадров второй серии посередине: кадры за обрезом не читаются.
    let frames_file = dir.path().join("broken").join("frames.bin");
    let length = std::fs::metadata(&frames_file).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&frames_file)
        .unwrap()
        .set_len(length / 2)
        .unwrap();

    let report = analyze_entries(
        dir.path(),
        &entries,
        &profile("absent"),
        &small_frame_settings(),
        RunOptions::default(),
        2,
    )
    .expect("прогон не падает из-за одной серии");
    let measured: Vec<&str> = report.series.iter().map(|series| series.series_id.as_str()).collect();
    assert_eq!(measured, vec!["good"]);
    assert_eq!(report.series[0].pairs.usable, 29);
    assert_eq!(report.failed_series.len(), 1, "{:?}", report.failed_series);
    assert_eq!(report.failed_series[0].series_id, "broken");
    assert!(!report.failed_series[0].reason.is_empty());
    let markdown = motion_calibration::markdown::render_markdown(&report);
    assert!(
        markdown.contains("broken (камера 2, handheld_synthetic): серия НЕ ПОСЧИТАНА"),
        "{markdown}"
    );
}
