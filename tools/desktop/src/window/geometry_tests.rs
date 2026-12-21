//! Проверки размера окна: стартовое вписывание, шаги масштаба, удержание пропорций.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use super::*;

fn phone() -> PhoneScreenProfile {
    PhoneScreenProfile::from_json(include_str!("../../../../device-profiles/oneplus-cph2447/screen.json")).unwrap()
}

fn monitor(logical_height: f64) -> Option<MonitorMetrics> {
    Some(MonitorMetrics {
        logical_height,
        refresh_millihertz: Some(60_000),
    })
}

#[test]
fn work_area_is_the_monitor_minus_the_reserve_with_a_fallback() {
    assert_eq!(work_area_height(monitor(1080.0)), 1080.0 - RESERVED_VERTICAL_LOGICAL_PX);
    assert_eq!(work_area_height(None), FALLBACK_WORK_AREA_HEIGHT_LOGICAL_PX);
    // Монитор ниже запаса или с мусорной высотой не даёт нулевую область.
    assert_eq!(work_area_height(monitor(50.0)), FALLBACK_WORK_AREA_HEIGHT_LOGICAL_PX);
    assert_eq!(
        work_area_height(monitor(f64::NAN)),
        FALLBACK_WORK_AREA_HEIGHT_LOGICAL_PX
    );
}

#[test]
fn starts_fitted_to_the_monitor_height_with_phone_proportions() {
    let profile = phone();
    let controller = ScaleController::new(&profile, work_area_height(monitor(1080.0))).unwrap();
    let size = controller.current_size(&profile);
    assert!((size.height - 984.0).abs() < 1e-9, "{size:?}");
    // Пропорции телефона 1080:2412.
    assert!((size.width / size.height - 1080.0 / 2412.0).abs() < 1e-9, "{size:?}");
}

#[test]
fn larger_smaller_and_fit_walk_the_scale_and_fit_returns_to_the_start() {
    let profile = phone();
    let mut controller = ScaleController::new(&profile, 984.0).unwrap();
    let start = controller.current_size(&profile);

    let larger = controller.step_larger(&profile);
    assert!(larger.height > start.height);
    let smaller = controller.step_smaller(&profile);
    assert!(
        (smaller.height - start.height).abs() < 1e-6,
        "larger затем smaller возвращают масштаб"
    );
    let tiny = controller.step_smaller(&profile);
    assert!(tiny.height < start.height);
    assert_eq!(controller.step_fit(&profile), start);
}

#[test]
fn larger_stops_at_the_natural_phone_size() {
    let profile = phone();
    let mut controller = ScaleController::new(&profile, 984.0).unwrap();
    let mut size = controller.current_size(&profile);
    for _ in 0..20 {
        size = controller.step_larger(&profile);
    }
    assert_eq!((size.width, size.height), (1080.0, 2412.0));
}

#[test]
fn steps_continue_from_the_size_the_user_dragged_to() {
    let profile = phone();
    let mut controller = ScaleController::new(&profile, 984.0).unwrap();
    // Пользователь растянул окно до 540 px шириной (масштаб 0,5) на экране со множителем 1.
    controller.observe_window_width(
        &profile,
        PhysicalSize {
            width_px: 540,
            height_px: 1206,
        },
        1.0,
    );
    let larger = controller.step_larger(&profile);
    assert!(
        (larger.width - 540.0 * WindowScale::STEP_FACTOR).abs() < 1e-6,
        "{larger:?}"
    );
}

#[test]
fn observing_a_window_on_a_scaled_screen_uses_logical_pixels() {
    let profile = phone();
    let mut controller = ScaleController::new(&profile, 984.0).unwrap();
    // 1080 физических px на экране с множителем 2 — это 540 логических: масштаб 0,5.
    controller.observe_window_width(
        &profile,
        PhysicalSize {
            width_px: 1080,
            height_px: 2412,
        },
        2.0,
    );
    assert!((controller.current_size(&profile).width - 540.0).abs() < 1e-6);
    // Нулевой множитель — мусор: масштаб остаётся прежним.
    let before = controller;
    controller.observe_window_width(
        &profile,
        PhysicalSize {
            width_px: 1080,
            height_px: 2412,
        },
        0.0,
    );
    assert_eq!(controller, before);
}

#[test]
fn proportion_keeper_snaps_a_dragged_window_and_does_not_repeat_a_refused_request() {
    let profile = phone();
    let mut keeper = ProportionKeeper::default();
    // Растянули вширь: пропорции телефона не те, просим узкое окно по высоте.
    let wide = PhysicalSize {
        width_px: 800,
        height_px: 1206,
    };
    let wanted = keeper.correction(&profile, wide).expect("пропорции нарушены");
    assert_eq!((wanted.width_px, wanted.height_px), (540, 1206));
    // Композитор ответил тем же размером (отказал): повторно не просим.
    assert_eq!(keeper.correction(&profile, wide), None);
    // Размер с пропорциями телефона — просить нечего, и прежний отказ забыт.
    assert_eq!(keeper.correction(&profile, wanted), None);
    assert!(keeper.correction(&profile, wide).is_some());
}

#[test]
fn proportion_keeper_converges_in_one_step_for_any_dragged_size() {
    let profile = phone();
    for width_px in (50..2000).step_by(37) {
        for height_px in (120..3000).step_by(53) {
            let mut keeper = ProportionKeeper::default();
            let dragged = PhysicalSize { width_px, height_px };
            if let Some(snapped) = keeper.correction(&profile, dragged) {
                // Подогнанный размер уже годен: второго запроса не будет (никакого «ползания» по пикселю).
                assert_eq!(keeper.correction(&profile, snapped), None, "{dragged:?} -> {snapped:?}");
                let ratio = f64::from(snapped.width_px) / f64::from(snapped.height_px);
                assert!((ratio - 1080.0 / 2412.0).abs() < 0.02, "{dragged:?} -> {snapped:?}");
            }
        }
    }
}

#[test]
fn proportion_keeper_ignores_pixel_rounding() {
    let profile = phone();
    let mut keeper = ProportionKeeper::default();
    // 440x984 — вписанное окно; композитор мог отдать 441x984 или 440x985.
    for size in [(440, 984), (441, 984), (440, 985), (440, 983)] {
        assert_eq!(
            keeper.correction(
                &profile,
                PhysicalSize {
                    width_px: size.0,
                    height_px: size.1
                }
            ),
            None,
            "{size:?}"
        );
    }
}
