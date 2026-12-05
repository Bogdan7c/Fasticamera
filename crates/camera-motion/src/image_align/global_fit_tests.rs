//! Выбор модели общей поправки по данным: аффинная или гомография (на заданных показаниях плиток).

use super::*;

const WIDTH: f64 = 4096.0;
const HEIGHT: f64 = 3072.0;

fn frame() -> FrameNormalization {
    FrameNormalization {
        center: BufferPoint::new(WIDTH / 2.0, HEIGHT / 2.0),
        half_extent_px: WIDTH / 2.0,
    }
}

fn selection() -> ModelSelection {
    ModelSelection {
        min_perspective_inliers: 8,
        significance_ratio: 10.0,
        noise_floor_px: 0.05,
    }
}

/// Детерминированный «шум»: равномерный в [−1, 1] (линейный конгруэнтный генератор).
fn noise_source(seed: u64) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 11) as f64 / (1_u64 << 53) as f64) * 2.0 - 1.0
    }
}

/// Плитки сетки `columns × rows`; сдвиг каждой — `field(q)` плюс шум до `noise_px` по каждой оси.
fn observations(
    columns: u32,
    rows: u32,
    noise_px: f64,
    field: impl Fn(BufferPoint) -> (f64, f64),
) -> Vec<TileObservation> {
    let mut noise = noise_source(7);
    let mut result = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let point = BufferPoint::new(
                (f64::from(column) + 0.5) * WIDTH / f64::from(columns),
                (f64::from(row) + 0.5) * HEIGHT / f64::from(rows),
            );
            let (dx, dy) = field(point);
            result.push(TileObservation {
                reference_point: point,
                displacement: (dx + noise_px * noise(), dy + noise_px * noise()),
                weight: 1.0,
            });
        }
    }
    result
}

/// Сдвиг гомографии с перспективным членом `g` (на пиксель) относительно центра кадра, плюс перенос.
fn perspective_field(g: f64) -> impl Fn(BufferPoint) -> (f64, f64) {
    move |point| {
        let (x, y) = (point.x - WIDTH / 2.0, point.y - HEIGHT / 2.0);
        let w = 1.0 + g * x;
        (x / w - x + 2.0, y / w - y - 1.0)
    }
}

fn worst_corner_error(fit: &RobustFit, field: &dyn Fn(BufferPoint) -> (f64, f64)) -> f64 {
    [(0.0, 0.0), (WIDTH, 0.0), (0.0, HEIGHT), (WIDTH, HEIGHT)]
        .into_iter()
        .map(|(x, y)| {
            let point = BufferPoint::new(x, y);
            let (found_x, found_y) = fit.correction.displacement_at(point);
            let (true_x, true_y) = field(point);
            (found_x - true_x).hypot(found_y - true_y)
        })
        .fold(0.0, f64::max)
}

#[test]
fn noisy_pure_translation_stays_affine_even_with_enough_tiles_for_perspective() {
    // Штатив: у всех плиток сдвиг ≈ 0 плюс шум 0,3 px. Два лишних параметра гомографии подогнали бы шум и
    // раздули ответ у краёв; значимого уменьшения остатка нет — модель остаётся аффинной.
    let tiles = observations(6, 4, 0.3, |_| (0.0, 0.0));

    let fit = fit_robust_correction(&tiles, frame(), 1.5, selection()).expect("подгонка");

    assert_eq!(fit.model, CorrectionModel::Affine);
}

#[test]
fn real_perspective_error_of_the_seed_is_recognized_and_removed() {
    // Ошибка поворота подсказки: у края кадра сдвиг растёт квадратично (g = 1e-6 на пиксель ≈ 4 px на краю).
    let field = perspective_field(1e-6);
    let tiles = observations(6, 4, 0.05, &field);

    let fit = fit_robust_correction(&tiles, frame(), 1.5, selection()).expect("подгонка");

    assert_eq!(fit.model, CorrectionModel::Perspective);
    let error = worst_corner_error(&fit, &field);
    assert!(error < 0.15, "ошибка по углам {error} px");
}

#[test]
fn too_few_tiles_for_perspective_fall_back_to_affine_on_the_same_data() {
    let field = perspective_field(1e-6);
    let tiles = observations(3, 2, 0.05, &field);

    let fit = fit_robust_correction(&tiles, frame(), 1.5, selection()).expect("подгонка");

    assert_eq!(fit.model, CorrectionModel::Affine);
}

#[test]
fn translation_fallback_recovers_single_row_shift_and_rejects_outliers() {
    // 3 согласные плитки на одной горизонтальной прямой + 1 выброс на той же прямой.
    let single_row = [
        TileObservation {
            reference_point: BufferPoint::new(500.0, 1500.0),
            displacement: (4.2, -2.1),
            weight: 1.0,
        },
        TileObservation {
            reference_point: BufferPoint::new(1500.0, 1500.0),
            displacement: (4.15, -2.05),
            weight: 1.0,
        },
        TileObservation {
            reference_point: BufferPoint::new(2500.0, 1500.0),
            displacement: (4.25, -2.15),
            weight: 1.0,
        },
        TileObservation {
            reference_point: BufferPoint::new(3500.0, 1500.0),
            displacement: (-12.0, 9.0),
            weight: 1.0,
        },
    ];
    let fit = fit_translation_correction(&single_row, frame(), 1.5, selection()).expect("2-DOF консенсус");
    assert_eq!(fit.model, CorrectionModel::Translation);
    assert_eq!(fit.is_inlier, vec![true, true, true, false]);
    let corner_disp = fit.correction.displacement_at(BufferPoint::new(WIDTH, HEIGHT));
    assert!((corner_disp.0 - 4.2).abs() < 0.05 && (corner_disp.1 + 2.1).abs() < 0.05);
    let corner_se = fit
        .uncertainty
        .standard_error_px_at(BufferPoint::new(WIDTH, HEIGHT))
        .expect("ковариация переноса");
    assert!(corner_se.is_finite() && corner_se > 0.0);
}
