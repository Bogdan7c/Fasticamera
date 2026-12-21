//! Кадр экрана настольной сборки совпадает с эталонным кадром экрана камеры того же состояния.

use super::golden::{Band, tolerance, worst_difference_in_bands};
use super::support::{DataDir, gpu_turn, launch_and_show, save_preview, snapshot_at_rest, stop};

/// Полоса интерфейса, которую можно сравнить с эталоном: низ экрана (затвор, кнопки у затвора, капсула режимов).
///
/// Верх не сравнивается, и это сознательно. Строка значков (y ≈ 280…340) у эталона `camera_unavailable` начинается
/// со значка вспышки, а у ПК без камеры сведений о вспышке нет: значка нет, ряд сдвинут. Выше значков — пустая
/// чёрная полоса, сравнение там ничего не доказывает. Середина — видоискатель: у эталона там испытательная
/// картинка, у ПК без камеры — чёрное.
const INTERFACE_BANDS: [Band; 1] = [Band {
    top_px: 1920,
    bottom_px: 2412,
}];

#[test]
fn desktop_screen_matches_the_camera_unavailable_golden_in_the_interface_bands() {
    let _turn = gpu_turn();
    let data = DataDir::new("golden");
    let Some(app) = launch_and_show(&data) else { return };
    let image = snapshot_at_rest(&app.control);
    save_preview("golden_camera_unavailable", &image);
    assert_eq!(
        (image.width, image.height),
        (1080, 2412),
        "экран телефона рисуется целиком (FR114)"
    );
    let (worst, y, x) = worst_difference_in_bands(&image, "camera_unavailable", &INTERFACE_BANDS);
    assert!(
        worst <= tolerance(),
        "расхождение с эталоном camera_unavailable {:.1}/255 у блока ({x},{y}), допуск {:.0}/255",
        worst * 255.0,
        tolerance() * 255.0
    );
    stop(app);
}
