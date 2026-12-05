//! Тесты совмещения: синтетическая сцена → мозаика BGGR → настоящий `from_mosaic` → `align`.
//! Проверяется итог (куда легли точки кадра, какие плитки названы выбросами), а не внутренние шаги.

use super::test_scene::{Capture, Rng, Scene, pyramid_of, pyramid_with_config, render_mosaic};
use super::{LumaPyramid, MosaicOrigin, TileState, align};
use crate::answer::ImageFailure;
use crate::config::{ImageAlignConfig, MotionConfig};
use crate::config_validation::{ImageAlignConfigError, PositiveImageSetting};
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 768;
const TEST_LEVELS: u32 = 4;
const TRUE_SHIFT: (f64, f64) = (3.37, -1.82);

/// Настройки по умолчанию, но с пирамидой по размеру тестового кадра (меньше, чем 12 Мп).
fn test_config() -> ImageAlignConfig {
    ImageAlignConfig {
        levels: TEST_LEVELS,
        ..MotionConfig::default().image
    }
}

fn capture() -> Capture {
    Capture::clean(WIDTH, HEIGHT)
}

fn reference_pyramid(capture: &Capture) -> LumaPyramid {
    let samples = render_mosaic(capture, &Scene::textured(), &|x, y| (x, y));
    pyramid_of(&samples, capture, TEST_LEVELS)
}

/// Цель видит сцену в точке `scene_point(p)` (истинное «цель → опорный кадр»).
fn target_pyramid(capture: &Capture, scene_point: &dyn Fn(f64, f64) -> (f64, f64)) -> LumaPyramid {
    let samples = render_mosaic(capture, &Scene::textured(), scene_point);
    pyramid_of(&samples, capture, TEST_LEVELS)
}

fn shifted(shift: (f64, f64)) -> impl Fn(f64, f64) -> (f64, f64) {
    move |x, y| (x + shift.0, y + shift.1)
}

/// Угол поворота и сдвиг вокруг центра кадра: истинное отображение цели в опорный кадр.
fn rotated_about_center(angle_deg: f64, shift: (f64, f64)) -> impl Fn(f64, f64) -> (f64, f64) {
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    let (center_x, center_y) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    move |x, y| {
        let (dx, dy) = (x - center_x, y - center_y);
        (
            center_x + cos * dx - sin * dy + shift.0,
            center_y + sin * dx + cos * dy + shift.1,
        )
    }
}

/// Точки проверки: углы кадра, середины сторон и центр.
fn probe_points() -> Vec<BufferPoint> {
    let (w, h) = (f64::from(WIDTH), f64::from(HEIGHT));
    [
        (0.0, 0.0),
        (w, 0.0),
        (0.0, h),
        (w, h),
        (w / 2.0, h / 2.0),
        (w / 2.0, 0.0),
        (0.0, h / 2.0),
    ]
    .into_iter()
    .map(|(x, y)| BufferPoint::new(x, y))
    .collect()
}

/// Наибольшее расхождение ответа с истиной по точкам проверки, пиксели буфера.
fn worst_error(transform: &TargetToReference, truth: &dyn Fn(f64, f64) -> (f64, f64)) -> f64 {
    probe_points()
        .into_iter()
        .map(|point| {
            let found = transform.map(point);
            let (expected_x, expected_y) = truth(point.x, point.y);
            (found.x - expected_x).hypot(found.y - expected_y)
        })
        .fold(0.0, f64::max)
}

fn align_pair(reference: &LumaPyramid, target: &LumaPyramid, seed: &TargetToReference) -> super::ImageFit {
    align(reference, target, seed, &test_config()).expect("совмещение сошлось")
}

#[test]
fn fractional_shift_is_recovered_from_identity_seed() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.05, "ошибка {error} px");
    assert_eq!(fit.evidence.total_tiles, 24);
    assert!(fit.evidence.inlier_tiles >= 22, "{:?}", fit.evidence);
    assert!(
        fit.evidence.residual.pixels() >= test_config().residual_noise_floor_px,
        "остаток не ниже шумового пола: {:?}",
        fit.evidence
    );
    assert!(fit.evidence.residual.pixels() < 0.08, "{:?}", fit.evidence);
}

#[test]
fn exact_seed_stays_exact() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));
    let seed = TargetToReference::translation(TRUE_SHIFT.0, TRUE_SHIFT.1);

    let fit = align_pair(&reference, &target, &seed);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.05, "ошибка {error} px");
}

#[test]
fn seed_that_misses_by_five_pixels_is_pulled_to_the_truth() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));
    let seed = TargetToReference::translation(TRUE_SHIFT.0 + 5.0, TRUE_SHIFT.1 - 5.0);

    let fit = align_pair(&reference, &target, &seed);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.05, "ошибка {error} px");
}

#[test]
fn small_rotation_with_shift_matches_the_frame_corners() {
    let truth = rotated_about_center(0.3, (2.4, -3.1));
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &truth);

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &truth);
    assert!(error < 0.1, "ошибка по углам {error} px");
}

#[test]
fn sensor_noise_of_high_iso_keeps_the_answer_within_tolerance() {
    let noisy = |seed| Capture {
        noise_sigma: 6.0,
        noise_seed: seed,
        ..capture()
    };
    let reference = reference_pyramid(&noisy(11));
    let target = target_pyramid(&noisy(22), &shifted(TRUE_SHIFT));

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.15, "ошибка {error} px");
}

#[test]
fn tripod_with_independent_noise_reports_no_motion() {
    let noisy = |seed| Capture {
        noise_sigma: 6.0,
        noise_seed: seed,
        ..capture()
    };
    let reference = reference_pyramid(&noisy(31));
    let target = target_pyramid(&noisy(32), &shifted((0.0, 0.0)));

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    // Сдвиг кадра — поправка в его середине (по углам добавляется ошибка экстраполяции поворота/масштаба).
    let (shift_x, shift_y) = fit
        .transform
        .displacement_at(BufferPoint::new(f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0));
    assert!(
        shift_x.abs() < 0.1 && shift_y.abs() < 0.1,
        "штатив даёт ложный сдвиг ({shift_x}, {shift_y}) px"
    );
}

/// Прямоугольник движущейся заплатки: плитки сетки 6×4 в столбцах 2–3 и ряду 1.
fn moving_patch_rect() -> (f64, f64, f64, f64) {
    let (tile_w, tile_h) = (f64::from(WIDTH) / 6.0, f64::from(HEIGHT) / 4.0);
    (2.0 * tile_w, tile_h, 4.0 * tile_w, 2.0 * tile_h)
}

#[test]
fn moving_patch_tiles_become_outliers_and_do_not_move_the_answer() {
    let (left, top, right, bottom) = moving_patch_rect();
    let scene_point = move |x: f64, y: f64| {
        let inside_patch = x >= left && x < right && y >= top && y < bottom;
        // Внутри заплатки предмет уехал ещё на (8, 5) пикселей — это не движение камеры.
        if inside_patch {
            (x + TRUE_SHIFT.0 + 8.0, y + TRUE_SHIFT.1 + 5.0)
        } else {
            (x + TRUE_SHIFT.0, y + TRUE_SHIFT.1)
        }
    };
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &scene_point);

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    // Допуск 0,07, а не 0,05: у гомографии (8 параметров) по сравнению с аффинной моделью (6) краевая
    // экстраполяция шума плиток чуть шире.
    assert!(error < 0.07, "заплатка сдвинула ответ на {error} px");
    for (index, tile) in fit.tiles.iter().enumerate() {
        let (column, row) = (index % 6, index / 6);
        let is_patch_tile = row == 1 && (column == 2 || column == 3);
        assert_eq!(
            matches!(tile.state, TileState::Outlier { .. }),
            is_patch_tile,
            "плитка {column},{row}: {:?}",
            tile.state
        );
    }
    assert_eq!(fit.evidence.inlier_tiles, 22);
}

#[test]
fn brightness_change_and_row_stripes_do_not_move_the_answer() {
    let flicker = Capture {
        brightness_gain: 1.2,
        stripe_gain: 1.05,
        ..capture()
    };
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&flicker, &shifted(TRUE_SHIFT));

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.05, "перемена яркости дала сдвиг {error} px");
}

#[test]
fn strong_exposure_change_with_tilted_gain_and_glare_does_not_move_the_answer() {
    // Жёсткий случай: экспозиция +40 %, засветка +60, усиление растёт сверху вниз на 40 % (линейно:
    // внутри плитки это ровно «наклон усиления»), и поверх сильное мерцание.
    let harsh = Capture {
        brightness_gain: 1.4,
        additive_glare: 60.0,
        vertical_gain_tilt: 0.4,
        stripe_gain: 1.1,
        ..capture()
    };
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&harsh, &shifted(TRUE_SHIFT));

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.06, "сильное изменение яркости дало сдвиг {error} px");
}

#[test]
fn flat_gray_scene_has_no_texture_to_align_on() {
    let flat = |seed| Capture {
        noise_sigma: 3.0,
        noise_seed: seed,
        ..capture()
    };
    let blank = |capture: &Capture| {
        let samples = vec![200_u16; (capture.width * capture.height) as usize];
        pyramid_of(&samples, capture, TEST_LEVELS)
    };

    let result = align(
        &blank(&flat(1)),
        &blank(&flat(2)),
        &TargetToReference::IDENTITY,
        &test_config(),
    );

    assert_eq!(
        result,
        Err(ImageFailure::TooFewInliers {
            inliers: 0,
            usable: 0,
            total: 24
        })
    );
}

#[test]
fn noisy_flat_scene_is_not_mistaken_for_texture() {
    let noise_only = |seed| {
        let capture = Capture {
            noise_sigma: 6.0,
            noise_seed: seed,
            ..capture()
        };
        let mut rng = Rng::new(seed);
        let samples: Vec<u16> = (0..capture.width * capture.height)
            .map(|_| (200.0 + 6.0 * rng.gaussian()).round() as u16)
            .collect();
        pyramid_of(&samples, &capture, TEST_LEVELS)
    };

    let result = align(
        &noise_only(5),
        &noise_only(6),
        &TargetToReference::IDENTITY,
        &test_config(),
    );

    assert!(
        matches!(
            result,
            Err(ImageFailure::TooFewInliers {
                usable: 0,
                total: 24,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn frames_of_different_size_are_rejected() {
    let reference = reference_pyramid(&capture());
    let smaller = Capture::clean(WIDTH - 64, HEIGHT);
    let target = target_pyramid(&smaller, &shifted((0.0, 0.0)));

    let result = align(&reference, &target, &TargetToReference::IDENTITY, &test_config());

    assert_eq!(result, Err(ImageFailure::SizeMismatch));
}

#[test]
fn pyramid_built_for_other_settings_or_tiles_too_small_are_named_outcomes() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted((0.0, 0.0)));

    let more_levels_than_pyramid = ImageAlignConfig {
        levels: TEST_LEVELS + 1,
        ..test_config()
    };
    assert_eq!(
        align(
            &reference,
            &target,
            &TargetToReference::IDENTITY,
            &more_levels_than_pyramid
        ),
        Err(ImageFailure::PyramidSettingsMismatch)
    );

    let tiny_tiles = ImageAlignConfig {
        tile_columns: 40,
        tile_rows: 30,
        ..test_config()
    };
    // Пирамида под сетку 6×4 — для сетки 40×30 она «не та».
    assert_eq!(
        align(&reference, &target, &TargetToReference::IDENTITY, &tiny_tiles),
        Err(ImageFailure::PyramidSettingsMismatch)
    );
    // Пирамида под сетку 40×30: плитки на грубом уровне мельче минимума.
    let mosaic = render_mosaic(&capture(), &Scene::textured(), &|x, y| (x, y));
    let tiny = pyramid_with_config(&mosaic, &capture(), &tiny_tiles, MosaicOrigin::BUFFER_CORNER);
    assert_eq!(
        align(&tiny, &tiny, &TargetToReference::IDENTITY, &tiny_tiles),
        Err(ImageFailure::FrameTooSmall)
    );
}

#[test]
fn align_leaves_both_pyramids_untouched() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));
    let (reference_before, target_before) = (reference.clone(), target.clone());

    let _ = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    assert_eq!(reference, reference_before);
    assert_eq!(target, target_before);
}

#[test]
fn tile_matches_report_buffer_centers_and_offsets_over_the_seed() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));
    let seed = TargetToReference::translation(TRUE_SHIFT.0 + 2.0, TRUE_SHIFT.1 - 2.0);

    let fit = align_pair(&reference, &target, &seed);

    // Плитка (0,0) шириной 1024/6 и высотой 192: середина в пикселях буфера, поправка поверх подсказки ≈ (−2, +2).
    let first = fit.tiles[0];
    assert!(
        (first.center.x - 1024.0 / 12.0).abs() < 4.0 && (first.center.y - 96.0).abs() < 4.0,
        "{:?}",
        first.center
    );
    let offset = first.offset_px().expect("плитка измерена");
    assert!(
        (offset.0 + 2.0).abs() < 0.1 && (offset.1 - 2.0).abs() < 0.1,
        "{offset:?}"
    );
    assert!(
        matches!(first.state, TileState::Inlier { residual_px, .. } if residual_px < 0.1),
        "{:?}",
        first.state
    );
}

/// Кадр настоящего размера (4096×3072) с настройками по умолчанию: проверяется точность, время печатается
/// (порога времени нет — он зависит от машины; замер сессии 04 после правки: align ≈ 116–120 мс, было 172–181).
/// Запуск: `cargo test --release -p camera-motion twelve_megapixel -- --ignored --nocapture`.
#[test]
#[ignore = "замер времени: тяжёлый, запускать вручную в release"]
fn twelve_megapixel_frame_builds_aligns_accurately_and_reports_time() {
    let full = Capture::clean(4096, 3072);
    let scene = Scene::textured();
    let reference_samples = render_mosaic(&full, &scene, &|x, y| (x, y));
    let target_samples = render_mosaic(&full, &scene, &shifted(TRUE_SHIFT));
    let defaults = MotionConfig::default().image;

    let started = std::time::Instant::now();
    let reference = pyramid_of(&reference_samples, &full, defaults.levels);
    let pyramid_time = started.elapsed();
    let target = pyramid_of(&target_samples, &full, defaults.levels);

    let started = std::time::Instant::now();
    let fit = align(&reference, &target, &TargetToReference::IDENTITY, &defaults).expect("совмещение сошлось");
    let align_time = started.elapsed();

    eprintln!("from_mosaic 4096x3072: {pyramid_time:?}; align (по умолчанию): {align_time:?}");
    let error = worst_error(&fit.transform, &shifted(TRUE_SHIFT));
    assert!(error < 0.05, "ошибка {error} px");
}

#[test]
fn large_roll_with_identity_seed_is_recovered_like_on_a_twelve_megapixel_frame() {
    // На кадре 4096×3072 крен 0,4° сдвигает дальние плитки (≈2000 px от центра) на ≈14 px. Тот же сдвиг
    // плиток на нашем кадре 1024×768 (≈500 px от центра) даёт крен 1,6°: проверяется, что старт
    // подгонки не режет плитки жёстким порогом до того, как найдена общая поправка.
    let truth = rotated_about_center(1.6, (2.4, -3.1));
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &truth);

    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let error = worst_error(&fit.transform, &truth);
    assert!(error < 0.15, "ошибка по углам {error} px");
    assert!(fit.evidence.inlier_tiles >= 20, "{:?}", fit.evidence);
}

/// Гомография поворота камеры вокруг оси y на `angle_mrad` при фокусе `focal_px` и центре кадра.
fn yaw_homography(angle_mrad: f64, focal_px: f64) -> TargetToReference {
    let (sin, cos) = (angle_mrad * 1e-3).sin_cos();
    let (center_x, center_y) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    let to_camera = TargetToReference {
        matrix: [
            [1.0 / focal_px, 0.0, -center_x / focal_px],
            [0.0, 1.0 / focal_px, -center_y / focal_px],
            [0.0, 0.0, 1.0],
        ],
    };
    let rotation = TargetToReference {
        matrix: [[cos, 0.0, sin], [0.0, 1.0, 0.0], [-sin, 0.0, cos]],
    };
    let to_pixels = TargetToReference {
        matrix: [[focal_px, 0.0, center_x], [0.0, focal_px, center_y], [0.0, 0.0, 1.0]],
    };
    to_camera.then(&rotation).then(&to_pixels)
}

#[test]
fn gyro_rotation_error_with_perspective_terms_is_removed_to_the_corners() {
    // Подсказка ошибается в повороте на 3 мрад (f = 1000): это гомография, у которой сдвиг растёт к краю
    // (Δx ≈ fθ(1 + (x/f)²)). Истина — кадры совпадают. Аффинная поправка оставляла около десятой доли.
    let seed = yaw_homography(3.0, 1000.0);
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &|x, y| (x, y));

    let fit = align_pair(&reference, &target, &seed);

    let error = worst_error(&fit.transform, &|x, y| (x, y));
    assert!(error < 0.05, "ответ расходится с тождеством на {error} px по углам");
}

#[test]
fn invalid_settings_are_a_named_failure_not_a_panic_or_a_silent_answer() {
    let reference = reference_pyramid(&capture());
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));
    let zero_threshold = ImageAlignConfig {
        outlier_threshold_px: 0.0,
        ..test_config()
    };
    assert_eq!(
        align(&reference, &target, &TargetToReference::IDENTITY, &zero_threshold),
        Err(ImageFailure::InvalidSettings(ImageAlignConfigError::NotPositive {
            setting: PositiveImageSetting::OutlierThresholdPx
        }))
    );
    // Ноль итераций: раньше каждая плитка «измерялась» со сдвигом подсказки, и ответ подтверждал подсказку.
    let no_iterations = ImageAlignConfig {
        max_iterations_per_level: 0,
        ..test_config()
    };
    assert_eq!(
        align(
            &reference,
            &target,
            &TargetToReference::translation(7.5, -3.25),
            &no_iterations
        ),
        Err(ImageFailure::InvalidSettings(ImageAlignConfigError::NoIterations))
    );
}

#[test]
fn clipped_reference_does_not_confirm_the_seed() {
    // Опорный кадр — сплошной пересвет, у цели фактура. Подсказка (7,5; −3,25) ничем не подтверждена:
    // раньше все плитки выходили «измеренными» со сдвигом 0 поверх подсказки, и ответ был «подсказка
    // верна, ошибка 0,05 px».
    let flat = vec![1023_u16; (WIDTH * HEIGHT) as usize];
    let reference = pyramid_of(&flat, &capture(), TEST_LEVELS);
    let target = target_pyramid(&capture(), &shifted(TRUE_SHIFT));
    let result = align(
        &reference,
        &target,
        &TargetToReference::translation(7.5, -3.25),
        &test_config(),
    );
    assert!(
        matches!(
            result,
            Err(ImageFailure::TooFewInliers {
                inliers: 0,
                usable: 0,
                total: 24
            })
        ),
        "{result:?}"
    );
}

#[test]
fn mosaic_that_starts_inside_the_buffer_is_aligned_in_buffer_coordinates() {
    // Мозаика — вырезка 1024×768, начинающаяся в (512, 256) буфера. Истина — поворот 0,3° вокруг точки
    // буфера (2048, 1536) (оптическая ось полного кадра) плюс сдвиг: в координатах вырезки это другой
    // перенос, и без учёта начала ответ разошёлся бы с истиной на пиксели.
    let origin = MosaicOrigin { left: 512, top: 256 };
    let (offset_x, offset_y) = (f64::from(origin.left), f64::from(origin.top));
    let (sin, cos) = 0.3_f64.to_radians().sin_cos();
    let truth = move |x: f64, y: f64| {
        let (dx, dy) = (x - 2048.0, y - 1536.0);
        (2048.0 + cos * dx - sin * dy + 1.2, 1536.0 + sin * dx + cos * dy - 0.7)
    };
    let in_buffer = move |x: f64, y: f64| (x + offset_x, y + offset_y);
    let config = test_config();
    let reference_mosaic = render_mosaic(&capture(), &Scene::textured(), &in_buffer);
    let target_mosaic = render_mosaic(&capture(), &Scene::textured(), &move |x, y| {
        let (buffer_x, buffer_y) = in_buffer(x, y);
        truth(buffer_x, buffer_y)
    });
    let reference = pyramid_with_config(&reference_mosaic, &capture(), &config, origin);
    let target = pyramid_with_config(&target_mosaic, &capture(), &config, origin);

    let fit = align(&reference, &target, &TargetToReference::IDENTITY, &config).expect("совмещение сошлось");

    let worst = probe_points()
        .into_iter()
        .map(|point| {
            let buffer_point = BufferPoint::new(point.x + offset_x, point.y + offset_y);
            let found = fit.transform.map(buffer_point);
            let (expected_x, expected_y) = truth(buffer_point.x, buffer_point.y);
            (found.x - expected_x).hypot(found.y - expected_y)
        })
        .fold(0.0, f64::max);
    assert!(worst < 0.1, "ошибка в координатах буфера {worst} px");
    // Центры плиток — тоже в координатах буфера.
    let first = fit.tiles[0].center;
    assert!(
        (first.x - (offset_x + 1024.0 / 12.0)).abs() < 4.0 && (first.y - (offset_y + 96.0)).abs() < 4.0,
        "{first:?}"
    );
}

#[test]
fn expected_error_is_the_error_of_the_transform_not_the_scatter_of_one_tile() {
    let noisy = |seed| Capture {
        noise_sigma: 6.0,
        noise_seed: seed,
        ..capture()
    };
    let reference = reference_pyramid(&noisy(41));
    let target = target_pyramid(&noisy(42), &shifted(TRUE_SHIFT));
    let fit = align_pair(&reference, &target, &TargetToReference::IDENTITY);

    let center = BufferPoint::new(f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    let expected = fit.expected_error_at(center).pixels();
    let (found_x, found_y) = fit.transform.displacement_at(center);
    let actual = (found_x - TRUE_SHIFT.0).hypot(found_y - TRUE_SHIFT.1);
    // Ошибка общей поправки у центра заметно меньше разброса одной плитки (√n согласных)…
    assert!(
        expected < 0.6 * fit.evidence.residual.pixels(),
        "ожидаемая {expected} против разброса плитки {}",
        fit.evidence.residual.pixels()
    );
    // …но не меньше пола и согласуется с настоящей ошибкой по порядку величины.
    assert!(expected >= test_config().residual_noise_floor_px);
    assert!(
        actual < 4.0 * expected,
        "настоящая ошибка {actual} при ожидаемой {expected}"
    );
    // К краю кадра (экстраполяция поворота и масштаба) ошибка поправки растёт.
    assert!(fit.expected_error_at(BufferPoint::new(0.0, 0.0)).pixels() >= expected);
}

/// Мозаика, у которой вне полосы строк `kept_rows` (в пикселях мозаики) ровный серый: фактура только в полосе.
fn texture_only_in_rows(
    capture: &Capture,
    scene_point: &dyn Fn(f64, f64) -> (f64, f64),
    kept_rows: std::ops::Range<u32>,
) -> LumaPyramid {
    let mut samples = render_mosaic(capture, &Scene::textured(), scene_point);
    for (index, sample) in samples.iter_mut().enumerate() {
        let row = index as u32 / capture.width;
        if !kept_rows.contains(&row) {
            *sample = 200;
        }
    }
    pyramid_of(&samples, capture, TEST_LEVELS)
}

#[test]
fn tiles_gathered_in_one_band_fall_back_to_translation_or_reject_when_disabled() {
    // Фактура только в одном ряду плиток (строки 192..384 мозаики):
    // 1) При выключенном 2-DOF фоллбеке аффинной модели по другой оси опоры нет -> TooFewInliers.
    let truth_rot = rotated_about_center(0.1, (1.0, 1.0));
    let (sin, cos) = 0.1_f64.to_radians().sin_cos();
    let (cx, cy) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    let seed = TargetToReference {
        matrix: [
            [cos, -sin, cx - cos * cx + sin * cy + 1.0],
            [sin, cos, cy - sin * cx - cos * cy + 1.0],
            [0.0, 0.0, 1.0],
        ],
    };
    let reference = texture_only_in_rows(&capture(), &|x, y| (x, y), 192..384);
    let target_rot = texture_only_in_rows(&capture(), &truth_rot, 192..384);
    let no_fallback_cfg = ImageAlignConfig {
        allow_translation_fallback: false,
        ..test_config()
    };
    let disabled_res = align(&reference, &target_rot, &seed, &no_fallback_cfg);
    assert!(
        matches!(
            disabled_res,
            Err(ImageFailure::TooFewInliers {
                usable: 6,
                total: 24,
                ..
            })
        ),
        "{disabled_res:?}"
    );

    // 2) При включённом 2-DOF фоллбеке (по умолчанию) сценка с фактурой только в одной горизонтальной полосе
    //    (граница полосы задана гладко в субпиксельных координатах сцены без ступеньки на сетке Байера)
    //    точно совмещается без разлёта углов (< 0.25 px).
    let smooth_band = |shift: (f64, f64), width_cols: Option<f64>| {
        let mut samples = render_mosaic(&capture(), &Scene::textured(), &shifted(shift));
        for row in 0..HEIGHT {
            for col in 0..WIDTH {
                let sy = f64::from(row) + shift.1;
                let sx = f64::from(col) + shift.0;
                // Плавный переход шириной 16 px в координатах сцены убирает целое квантование края маски.
                let wy = ((sy - 196.0) / 16.0).clamp(0.0, 1.0) * ((380.0 - sy) / 16.0).clamp(0.0, 1.0);
                let wx = width_cols.map_or(1.0, |limit| ((limit - sx) / 16.0).clamp(0.0, 1.0));
                let w = wy * wx;
                let idx = (row * WIDTH + col) as usize;
                let val = 200.0 + (f64::from(samples[idx]) - 200.0) * w;
                samples[idx] = val.round().clamp(0.0, 1023.0) as u16;
            }
        }
        pyramid_of(&samples, &capture(), TEST_LEVELS)
    };
    let shift = (2.4, -1.6);
    let band_ref = smooth_band((0.0, 0.0), None);
    let band_tgt = smooth_band(shift, None);
    let fit = align(&band_ref, &band_tgt, &TargetToReference::IDENTITY, &test_config())
        .expect("одна полоса фактуры должна совмещаться через 2-DOF перенос");
    let err = worst_error(&fit.transform, &shifted(shift));
    assert!(err < 0.25, "ошибка 2-DOF переноса {err} px");
    let expected = fit.expected_error_at(BufferPoint::new(0.0, 0.0)).pixels();
    assert!(expected.is_finite() && expected >= 0.05, "expected_error={expected}");
}

#[test]
fn three_inliers_in_single_band_succeed_and_two_inliers_are_rejected() {
    // 3 согласные плитки (остальные без фактуры) при min_translation_inliers=3 должны совмещаться,
    // а при min_translation_inliers=4 — честно отвергаться.
    let make_3tile_band = |shift: (f64, f64)| {
        let mut samples = render_mosaic(&capture(), &Scene::textured(), &shifted(shift));
        for row in 0..HEIGHT {
            for col in 0..WIDTH {
                let sy = f64::from(row) + shift.1;
                let sx = f64::from(col) + shift.0;
                let wy = ((sy - 196.0) / 16.0).clamp(0.0, 1.0) * ((380.0 - sy) / 16.0).clamp(0.0, 1.0);
                let wx = ((480.0 - sx) / 16.0).clamp(0.0, 1.0);
                let w = wy * wx;
                let idx = (row * WIDTH + col) as usize;
                let val = 200.0 + (f64::from(samples[idx]) - 200.0) * w;
                samples[idx] = val.round().clamp(0.0, 1023.0) as u16;
            }
        }
        pyramid_of(&samples, &capture(), TEST_LEVELS)
    };
    let shift = (1.75, -0.9);
    let reference = make_3tile_band((0.0, 0.0));
    let target = make_3tile_band(shift);

    let fit = align(&reference, &target, &TargetToReference::IDENTITY, &test_config())
        .expect("3 согласные плитки должны совмещаться");
    assert_eq!(fit.evidence.inlier_tiles, 3);
    assert!(worst_error(&fit.transform, &shifted(shift)) < 0.25);

    let stricter = ImageAlignConfig {
        min_translation_inliers: 4,
        ..test_config()
    };
    let rejected = align(&reference, &target, &TargetToReference::IDENTITY, &stricter);
    assert!(
        matches!(rejected, Err(ImageFailure::TooFewInliers { .. })),
        "{rejected:?}"
    );
}

#[test]
fn fine_strong_texture_with_low_noise_is_not_mistaken_for_noise() {
    // Весь кадр — мелкая сильная фактура, шум малый (σ = 1 на отсчёт), сдвиг в долю 0,25 пикселя уровня
    // (там «залипание» на целые доли сильнее всего). Оценка шума по одному кадру принимала фактуру за шум
    // (≈30 вместо 2), и поправка шума опорного кадра тянула ответ к целым долям: ошибка ≈ 0,09 px.
    let scene = Scene::fine_textured();
    let shift = (0.5, 0.5);
    let noisy = |seed| Capture {
        noise_sigma: 1.0,
        noise_seed: seed,
        ..capture()
    };
    let reference = pyramid_of(&render_mosaic(&noisy(3), &scene, &|x, y| (x, y)), &noisy(3), 3);
    let target = pyramid_of(&render_mosaic(&noisy(4), &scene, &shifted(shift)), &noisy(4), 3);
    let config = ImageAlignConfig {
        levels: 3,
        finest_level: 0,
        ..MotionConfig::default().image
    };

    let fit = align(&reference, &target, &TargetToReference::IDENTITY, &config).expect("совмещение сошлось");

    let error = worst_error(&fit.transform, &shifted(shift));
    assert!(error < 0.04, "ошибка {error} px");
}
