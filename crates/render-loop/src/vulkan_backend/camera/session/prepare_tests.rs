//! Окно файла без стабилизации: кадрировка «точка в точку» даёт варпу ровно кадр `1:1` (варпа нет), зум идёт от него.

use camera_contract::geometry::{PixelRect, PixelSize};
use video_stabilization::FramingPolicy;

use super::build_digital_zoom_warp;

const FILE_4K: ash::vk::Extent2D = ash::vk::Extent2D {
    width: 3840,
    height: 2160,
};

fn valid_main() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    }
}

/// Прямоугольник кадрирования приложения при зуме `zoom` на основной камере: вписанный `16:9`, поделённый на зум,
/// вокруг оптической оси (выше центра на `21` px).
fn app_crop(zoom: u32) -> PixelRect {
    let width = 4096 / zoom;
    let height = 2304 / zoom;
    PixelRect {
        left: (4096 - width) / 2,
        top: 1514 - height / 2,
        size: PixelSize::new(width, height),
    }
}

fn window(framing: FramingPolicy, crop: PixelRect) -> PixelRect {
    framing.window_in(crop, valid_main(), PixelSize::new(FILE_4K.width, FILE_4K.height))
}

/// «Точка в точку» на зуме `1.0×`: окно — ровно `3840×2160` по центру, варпа нет (кадр без ресэмплинга).
/// Полный угол обзора на том же зуме — окно `4096×2304`, которое варп ужимает в файл: варп есть. Тест падает, если
/// окно не приходит из политики кадрировки (тогда `1:1` недостижим и кадр на `50/60 к/с` остаётся мыльным).
#[test]
fn pixel_exact_unit_window_needs_no_warp_and_full_view_does() {
    let exact_window = window(FramingPolicy::SensorPixelExact, app_crop(1));
    assert_eq!(exact_window.size, PixelSize::new(3840, 2160));
    assert!(
        build_digital_zoom_warp(valid_main(), exact_window, FILE_4K).is_none(),
        "окно 1:1 по центру не требует варпа"
    );
    let full_window = window(FramingPolicy::FullFieldOfView, app_crop(1));
    assert_eq!(full_window.size, PixelSize::new(4096, 2304));
    assert!(
        build_digital_zoom_warp(valid_main(), full_window, FILE_4K).is_some(),
        "окно 4096x2304 в файл 3840 — ресэмплинг варпом"
    );
}

/// Цифровой зум на «точке в точку» считается от окна `3840`: на `2.0×` окно `1920×1080` пикселей сенсора (увеличение
/// в `2` раза поверх `1:1`), и оно целиком лежит внутри окна `1.0×` — поле обработки строится вокруг него.
#[test]
fn pixel_exact_zoom_counts_from_the_unit_window_and_stays_inside_it() {
    let unit = window(FramingPolicy::SensorPixelExact, app_crop(1));
    for zoom in [2_u32, 4] {
        let zoomed = window(FramingPolicy::SensorPixelExact, app_crop(zoom));
        assert_eq!(zoomed.size, PixelSize::new(3840 / zoom, 2160 / zoom), "зум {zoom}×");
        assert!(
            zoomed.left >= unit.left
                && zoomed.top >= unit.top
                && zoomed.left + zoomed.size.width <= unit.left + unit.size.width
                && zoomed.top + zoomed.size.height <= unit.top + unit.size.height,
            "окно зума {zoom}× {zoomed:?} вне окна 1.0× {unit:?}"
        );
        assert!(
            build_digital_zoom_warp(valid_main(), zoomed, FILE_4K).is_some(),
            "зум {zoom}× идёт варпом"
        );
    }
}
