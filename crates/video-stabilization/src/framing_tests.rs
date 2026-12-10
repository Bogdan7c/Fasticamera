//! Кадрировка «точка в точку»: окно ровно в пиксели файла там, где сенсору хватает пикселей, и без изменений там, где нет.

use camera_contract::geometry::{PixelRect, PixelSize};

use super::*;

const FILE_4K: PixelSize = PixelSize::new(3840, 2160);

fn valid(width: u32, height: u32) -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(width, height),
    }
}

/// Прямоугольник кадрирования приложения при зуме `1.0×`: вписанный 16:9, сдвинут к оптической оси (вверх на 21 px).
fn app_crop_main() -> PixelRect {
    PixelRect {
        left: 0,
        top: 362,
        size: PixelSize::new(4096, 2304),
    }
}

#[test]
fn exact_floor_is_the_sensor_to_file_ratio_and_full_view_has_no_floor() {
    let main = PixelSize::new(4096, 3072);
    assert!((FramingPolicy::SensorPixelExact.crop_floor(main, FILE_4K) - 4096.0 / 3840.0).abs() < 1e-9);
    assert_eq!(FramingPolicy::FullFieldOfView.crop_floor(main, FILE_4K), 1.0);
    // Ширик 4000: тоже хватает на 3840; фронталка 2304 < 3840 — пикселей не хватает, пола нет.
    assert!(
        (FramingPolicy::SensorPixelExact.crop_floor(PixelSize::new(4000, 3000), FILE_4K) - 4000.0 / 3840.0).abs()
            < 1e-9
    );
    assert_eq!(
        FramingPolicy::SensorPixelExact.crop_floor(PixelSize::new(2304, 1728), FILE_4K),
        1.0
    );
}

#[test]
fn exact_window_is_exactly_the_file_size_in_sensor_pixels_with_even_edges() {
    let window = FramingPolicy::SensorPixelExact.window_in(app_crop_main(), valid(4096, 3072), FILE_4K);
    assert_eq!(window.size, PixelSize::new(3840, 2160));
    assert_eq!((window.left % 2, window.top % 2), (0, 0));
    // Окно 1.0× — по центру полезной области (оптическая ось сдвинула бы его на 21 px и сломала кадр без варпа).
    assert_eq!((window.left, window.top), (128, 456));
}

#[test]
fn full_view_and_short_sensors_keep_the_app_crop_untouched() {
    let crop = app_crop_main();
    assert_eq!(
        FramingPolicy::FullFieldOfView.window_in(crop, valid(4096, 3072), FILE_4K),
        crop
    );
    let front_crop = PixelRect {
        left: 0,
        top: 214,
        size: PixelSize::new(2304, 1296),
    };
    assert_eq!(
        FramingPolicy::SensorPixelExact.window_in(front_crop, valid(2304, 1728), FILE_4K),
        front_crop
    );
}

#[test]
fn exact_window_keeps_the_guard_from_the_sensor_edge_and_zoomed_windows_stay_inside_the_unit_window() {
    // Ширик: окно 3840 в 4000, ось смещена влево на 241 px — окно упирается в край, но кайма остаётся.
    let valid_area = valid(4000, 3000);
    let unit = |zoom: f64| {
        let width = (4000.0 / zoom) as u32 & !1;
        let height = (2250.0 / zoom) as u32 & !1;
        let crop = PixelRect {
            left: (1759.0 - f64::from(width) / 2.0).max(0.0) as u32 & !1,
            top: (1495.0 - f64::from(height) / 2.0).max(0.0) as u32 & !1,
            size: PixelSize::new(width, height),
        };
        FramingPolicy::SensorPixelExact.window_in(crop, valid_area, FILE_4K)
    };
    let unit_window = unit(1.0);
    assert_eq!(unit_window.size, PixelSize::new(3840, 2160));
    assert_eq!(unit_window.left, (4000 - 3840) / 2, "окно 1.0× — по центру области");
    for zoom in [1.01, 1.05, 1.5, 2.0, 4.0] {
        let zoomed = unit(zoom);
        assert!(
            zoomed.left >= unit_window.left
                && zoomed.top >= unit_window.top
                && zoomed.left + zoomed.size.width <= unit_window.left + unit_window.size.width
                && zoomed.top + zoomed.size.height <= unit_window.top + unit_window.size.height,
            "окно зума {zoom}× {zoomed:?} вышло за окно 1.0× {unit_window:?}"
        );
    }
}
