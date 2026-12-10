//! Таблица «сенсор × файл × режим → поле обработки» и проверки её свойств геометрией.

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use video_contract::{HorizonBehavior, StabilizationMode};

use super::*;

const MAIN_SENSOR: PixelSize = PixelSize::new(4096, 3072);
const ULTRA_WIDE_SENSOR: PixelSize = PixelSize::new(4000, 3000);
const FRONT_SENSOR: PixelSize = PixelSize::new(2304, 1728);
const FILE_4K: PixelSize = PixelSize::new(3840, 2160);
const FILE_1080P: PixelSize = PixelSize::new(1920, 1080);
const FILE_720P: PixelSize = PixelSize::new(1280, 720);

fn request(mode: StabilizationMode, horizon: HorizonBehavior) -> ProcessingFieldRequest {
    ProcessingFieldRequest {
        mode,
        horizon_behavior: horizon,
        leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        framing: FramingPolicy::FullFieldOfView,
    }
}

fn field_of(request: ProcessingFieldRequest, sensor: PixelSize, file: PixelSize) -> ProcessingField {
    request.resolve(sensor, file).expect("запрос продукта разрешается")
}

#[test]
fn off_field_is_the_one_by_one_window_plus_guard() {
    // Окно 1.0× — вписанный в сенсор 16:9: у основной камеры 4096×2304 (ширина сенсора, а не 3840 файла).
    let field = field_of(ProcessingFieldRequest::UNSTABILIZED, MAIN_SENSOR, FILE_4K);
    assert_eq!(field.window_width_px(), 4096);
    assert_eq!(field.size(), PixelSize::new(4096, 2304 + 2 * 32));
    // Для 1080p окно то же (поле уменьшают до файла уже в ISP), а у ширика окно по его ширине 4000.
    let ultra = field_of(ProcessingFieldRequest::UNSTABILIZED, ULTRA_WIDE_SENSOR, FILE_1080P);
    assert_eq!(ultra.window_width_px(), 4000);
    assert_eq!(ultra.size(), PixelSize::new(4000, 2250 + 64));
}

#[test]
fn active_modes_get_the_room_their_crop_gives_in_both_axes() {
    let standard = field_of(
        request(StabilizationMode::Standard, HorizonBehavior::Disabled),
        MAIN_SENSOR,
        FILE_4K,
    );
    let action = field_of(
        request(StabilizationMode::Action, HorizonBehavior::Disabled),
        MAIN_SENSOR,
        FILE_4K,
    );
    // Окно Standard: 4096 / 1.08 = 3793 × 2133; запас кропа 151.7 px на сторону + кайма 32 px.
    assert_eq!(standard.window_width_px(), 3793);
    assert_eq!(standard.size(), PixelSize::new(4096, 2502));
    // Окно Action: 4096 / 1.18 = 3471 × 1953; запас 312.4 px на сторону + кайма.
    assert_eq!(action.window_width_px(), 3471);
    assert_eq!(action.size(), PixelSize::new(4096, 2642));
    assert!(
        standard.size().height < action.size().height,
        "Action требует больше поля, чем Standard"
    );
}

#[test]
fn horizon_gets_full_sensor_for_leveling_and_a_square_for_the_full_turn() {
    let leveling = field_of(
        request(StabilizationMode::Horizon, HorizonBehavior::Leveling),
        MAIN_SENSOR,
        FILE_4K,
    );
    assert_eq!(leveling.size(), MAIN_SENSOR);
    let lock = field_of(
        request(StabilizationMode::Horizon, HorizonBehavior::Full360Lock),
        MAIN_SENSOR,
        FILE_1080P,
    );
    assert_eq!(lock.size(), PixelSize::new(3072, 3072));
}

#[test]
fn field_never_exceeds_the_valid_area_and_front_camera_stays_inside_it() {
    for sensor in [MAIN_SENSOR, ULTRA_WIDE_SENSOR, FRONT_SENSOR] {
        for file in [FILE_4K, FILE_1080P, FILE_720P] {
            for (mode, horizon) in [
                (StabilizationMode::Off, HorizonBehavior::Disabled),
                (StabilizationMode::Standard, HorizonBehavior::Disabled),
                (StabilizationMode::Action, HorizonBehavior::Disabled),
                (StabilizationMode::Horizon, HorizonBehavior::Leveling),
                (StabilizationMode::Horizon, HorizonBehavior::Full360Lock),
            ] {
                let field = field_of(request(mode, horizon), sensor, file);
                assert!(
                    field.size().width <= sensor.width && field.size().height <= sensor.height,
                    "{sensor:?} {file:?} {mode:?}"
                );
                assert_eq!(field.size().width % 2, 0);
                assert_eq!(field.size().height % 2, 0);
            }
        }
    }
}

#[test]
fn zoom_window_at_the_calibrated_optical_axis_always_lies_inside_the_field() {
    // Окно цифрового зума 1.0×…4× у калиброванной оптической оси (основная камера: ось выше центра на ≈ 21 px,
    // ширик: на ≈ 5 px) обязано целиком лежать в поле: иначе край кадра рисовался бы «растянутым». Сдвиг окна
    // самим стабилизатором проверяет `tests/processing_field_reach.rs`.
    let axes = [
        (MAIN_SENSOR, 2040.29_f32, 1515.43_f32),
        (ULTRA_WIDE_SENSOR, 1759.31, 1494.78),
        (FRONT_SENSOR, 1152.0, 864.0),
    ];
    for (sensor, axis_x, axis_y) in axes {
        let valid = PixelRect {
            left: 0,
            top: 0,
            size: sensor,
        };
        for (mode, horizon) in [
            (StabilizationMode::Off, HorizonBehavior::Disabled),
            (StabilizationMode::Standard, HorizonBehavior::Disabled),
            (StabilizationMode::Action, HorizonBehavior::Disabled),
        ] {
            let field = field_of(request(mode, horizon), sensor, FILE_4K).centered_rect_in(valid);
            for zoom in [1.0_f32, 1.0001, 1.05, 1.5, 2.0, 4.0] {
                let crop = ViewfinderCrop {
                    aspect: CropAspect::SIXTEEN_BY_NINE,
                    zoom: ZoomFactor::new(zoom).expect("зум"),
                    center: CropCenter::BufferPixel { x: axis_x, y: axis_y },
                };
                let window = crop.resolve(valid).expect("окно зума");
                assert!(
                    window.left >= field.left
                        && window.top >= field.top
                        && window.left + window.size.width <= field.left + field.size.width
                        && window.top + window.size.height <= field.top + field.size.height,
                    "окно зума {zoom}× {window:?} вышло из поля {field:?} ({sensor:?}, {mode:?})"
                );
            }
        }
    }
}

#[test]
fn scale_to_file_is_window_over_file_so_the_window_stays_one_to_one() {
    let standard = field_of(
        request(StabilizationMode::Standard, HorizonBehavior::Disabled),
        MAIN_SENSOR,
        FILE_1080P,
    );
    let scale = standard.sensor_px_per_file_px(FILE_1080P);
    assert!((scale - 3793.0 / 1920.0).abs() < 1e-9, "масштаб {scale}");
    // 4K: окно почти равно файлу, ISP читает его 1:1 (≈ 0.99), уменьшать до шумодава нечего.
    let standard_4k = field_of(
        request(StabilizationMode::Standard, HorizonBehavior::Disabled),
        MAIN_SENSOR,
        FILE_4K,
    );
    assert!(standard_4k.sensor_px_per_file_px(FILE_4K) < 1.0);
}

#[test]
fn field_is_centered_even_aligned_and_grows_only_up_to_the_valid_area() {
    let valid = PixelRect {
        left: 0,
        top: 0,
        size: MAIN_SENSOR,
    };
    let field = field_of(
        request(StabilizationMode::Standard, HorizonBehavior::Disabled),
        MAIN_SENSOR,
        FILE_4K,
    );
    let rect = field.centered_rect_in(valid);
    assert_eq!((rect.left, rect.top), (0, 285 & !1));
    let grown = field.grown_by_cells((64, 456), MAIN_SENSOR);
    assert_eq!(grown.size(), MAIN_SENSOR, "прибавка пробы не выходит за сенсор");
    assert_eq!(
        grown.window_width_px(),
        field.window_width_px(),
        "прибавка поля не меняет окно"
    );
    let untouched = field.grown_by_cells((0, 0), MAIN_SENSOR);
    assert_eq!(untouched, field);
}

/// Запрос с кадрировкой «точка в точку» (`4K` на `50/60 к/с`).
fn exact_request(mode: StabilizationMode, horizon: HorizonBehavior) -> ProcessingFieldRequest {
    ProcessingFieldRequest {
        framing: FramingPolicy::SensorPixelExact,
        ..request(mode, horizon)
    }
}

/// Таблица `4K`: полный угол обзора (`24/30 к/с`) против «точки в точку» (`50/60 к/с`), основная камера `4096×3072`.
/// Без стабилизации окно сжимается с `4096×2304` до ровно `3840×2160`, поле — окно плюс кайма `8` px с каждой стороны
/// (было `16` px); `Standard` и `Action` не меняются вовсе — их кроп (`1.08×`, `1.18×`) уже уже, чем `1.067×`.
#[test]
fn four_k_table_exact_framing_narrows_only_the_unstabilized_field() {
    let rows = [
        (StabilizationMode::Off, (4096, 2368), 4096, (3856, 2176), 3840),
        (StabilizationMode::Standard, (4096, 2502), 3793, (4096, 2502), 3793),
        (StabilizationMode::Action, (4096, 2642), 3471, (4096, 2642), 3471),
    ];
    for (mode, full_field, full_window, exact_field, exact_window) in rows {
        let full = field_of(request(mode, HorizonBehavior::Disabled), MAIN_SENSOR, FILE_4K);
        let exact = field_of(exact_request(mode, HorizonBehavior::Disabled), MAIN_SENSOR, FILE_4K);
        println!(
            "{mode:?}: 24/30 поле {:?} окно {} | 50/60 поле {:?} окно {}",
            full.size(),
            full.window_width_px(),
            exact.size(),
            exact.window_width_px()
        );
        if mode == StabilizationMode::Off {
            assert_eq!(
                full.size(),
                PixelSize::new(full_field.0, full_field.1),
                "{mode:?} 24/30"
            );
            assert_eq!(full.window_width_px(), full_window, "{mode:?} 24/30");
            assert_eq!(
                exact.size(),
                PixelSize::new(exact_field.0, exact_field.1),
                "{mode:?} 50/60"
            );
            assert_eq!(exact.window_width_px(), exact_window, "{mode:?} 50/60");
        } else {
            assert_eq!(
                full.size(),
                PixelSize::new(full_field.0, full_field.1),
                "{mode:?} 24/30"
            );
            assert_eq!(full.window_width_px(), full_window, "{mode:?} 24/30");
            assert_eq!(
                exact, full,
                "{mode:?}: на 50/60 поле режима со стабилизацией не должно измениться"
            );
            assert_eq!(
                exact.size(),
                PixelSize::new(exact_field.0, exact_field.1),
                "{mode:?} 50/60"
            );
            assert_eq!(exact.window_width_px(), exact_window, "{mode:?} 50/60");
        }
    }
}

/// Окно `1.0×` без стабилизации на `4K` «точка в точку» равно файлу в пикселях сенсора на каждом сенсоре, которому
/// хватает пикселей (основная, ширик); фронталке не хватает — она остаётся как есть (поле = весь сенсор).
#[test]
fn exact_framing_window_is_the_file_size_where_the_sensor_has_enough_pixels() {
    for sensor in [MAIN_SENSOR, ULTRA_WIDE_SENSOR] {
        let exact = field_of(
            exact_request(StabilizationMode::Off, HorizonBehavior::Disabled),
            sensor,
            FILE_4K,
        );
        assert_eq!(exact.window_width_px(), 3840, "сенсор {sensor:?}");
        assert!(
            (exact.sensor_px_per_file_px(FILE_4K) - 1.0).abs() < 1e-9,
            "масштаб 1:1, сенсор {sensor:?}"
        );
        assert_eq!(exact.size(), PixelSize::new(3856, 2176), "сенсор {sensor:?}");
    }
    let front_full = field_of(
        request(StabilizationMode::Off, HorizonBehavior::Disabled),
        FRONT_SENSOR,
        FILE_4K,
    );
    let front_exact = field_of(
        exact_request(StabilizationMode::Off, HorizonBehavior::Disabled),
        FRONT_SENSOR,
        FILE_4K,
    );
    assert_eq!(
        front_exact, front_full,
        "фронталка: пикселей меньше файла, кадрировка не меняется"
    );
}

/// Формула политики на файлах меньше `4K`: окно ровно в размер файла (масштаб `1:1`). Приложение выбирает «точку в
/// точку» только для `4K` на `50/60 к/с`, так что на `1080p`/`720p` продукт живёт на полном угле обзора; тест
/// закрепляет, что формула и там не даёт окну стать меньше файла.
#[test]
fn exact_framing_on_smaller_files_is_the_floor_of_a_downscale_and_keeps_the_field() {
    for file in [FILE_1080P, FILE_720P] {
        let exact = field_of(
            exact_request(StabilizationMode::Off, HorizonBehavior::Disabled),
            MAIN_SENSOR,
            file,
        );
        // Окно 1:1 к файлу в пикселях сенсора: окно ровно в размер файла, поле — окно плюс кайма.
        assert_eq!(exact.window_width_px(), file.width, "{file:?}");
    }
}
