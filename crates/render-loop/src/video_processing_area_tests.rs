//! Область обработки: таблица «сенсор × файл × режим → поле, план и отношение к файлу».

use camera_contract::geometry::PixelRect;
use camera_contract::viewfinder_crop::ViewfinderCrop;
use isp_vulkan::viewfinder::{PreviewGridPlan, PreviewResolutionPolicy, PreviewSamplingMode};
use video_contract::{HorizonBehavior, StabilizationMode};
use video_stabilization::{FramingPolicy, HorizonLevelingCropPolicy};

use super::*;

const MAIN: PixelSize = PixelSize::new(4096, 3072);

fn area(mode: StabilizationMode, horizon: HorizonBehavior, file: (u32, u32)) -> VideoProcessingArea {
    VideoProcessingArea {
        request: ProcessingFieldRequest {
            mode,
            horizon_behavior: horizon,
            leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            framing: FramingPolicy::FullFieldOfView,
        },
        chain_extent: vk::Extent2D {
            width: file.0,
            height: file.1,
        },
        extra_margin_cells: (0, 0),
    }
}

/// Область с кадрировкой `framing` (`4K` на `50/60 к/с` — «точка в точку»).
fn framed_area(mode: StabilizationMode, framing: FramingPolicy) -> VideoProcessingArea {
    let mut area = area(mode, HorizonBehavior::Disabled, (3840, 2160));
    area.request.framing = framing;
    area
}

fn valid_of(size: PixelSize) -> PixelRect {
    PixelRect { left: 0, top: 0, size }
}

/// Обработанные пиксели плана (ячейки × 2 по каждой оси) — в тех же единицах, что в отчёте о цене.
fn processed_px(plan: &PreviewGridPlan) -> (u32, u32) {
    (plan.output_cells.width * 2, plan.output_cells.height * 2)
}

#[test]
fn product_area_table_main_camera() {
    // (режим, горизонт, файл, ожидаемые обработанные px)
    let rows = [
        (
            StabilizationMode::Off,
            HorizonBehavior::Disabled,
            (3840, 2160),
            (4096, 2368),
        ),
        (
            StabilizationMode::Standard,
            HorizonBehavior::Disabled,
            (3840, 2160),
            (4096, 2502),
        ),
        (
            StabilizationMode::Action,
            HorizonBehavior::Disabled,
            (3840, 2160),
            (4096, 2642),
        ),
        (
            StabilizationMode::Horizon,
            HorizonBehavior::Leveling,
            (3840, 2160),
            (4096, 3072),
        ),
        (
            StabilizationMode::Off,
            HorizonBehavior::Disabled,
            (1920, 1080),
            (1920, 1110),
        ),
        (
            StabilizationMode::Standard,
            HorizonBehavior::Disabled,
            (1920, 1080),
            (2074, 1266),
        ),
        (
            StabilizationMode::Horizon,
            HorizonBehavior::Full360Lock,
            (1920, 1080),
            (2336, 2336),
        ),
        (
            StabilizationMode::Horizon,
            HorizonBehavior::Full360Lock,
            (1280, 720),
            (1558, 1558),
        ),
    ];
    for (mode, horizon, file, expected) in rows {
        let plan = area(mode, horizon, file)
            .plan(valid_of(MAIN), SensorOrientation::Degrees90)
            .expect("план");
        assert_eq!(processed_px(&plan), expected, "{mode:?} {horizon:?} {file:?}");
        let file_px = f64::from(file.0) * f64::from(file.1);
        let processed = f64::from(expected.0) * f64::from(expected.1);
        println!(
            "таблица области: {mode:?} {horizon:?} файл {}x{} -> {}x{} ({:.2}x файла, {:?})",
            file.0,
            file.1,
            expected.0,
            expected.1,
            processed / file_px,
            plan.sampling
        );
    }
}

#[test]
fn four_k_is_read_one_to_one_and_hd_is_shrunk_before_the_denoiser() {
    let four_k = area(StabilizationMode::Standard, HorizonBehavior::Disabled, (3840, 2160))
        .plan(valid_of(MAIN), SensorOrientation::Degrees90)
        .unwrap();
    assert_eq!(four_k.sampling, PreviewSamplingMode::Native1x1);
    let hd = area(StabilizationMode::Standard, HorizonBehavior::Disabled, (1920, 1080))
        .plan(valid_of(MAIN), SensorOrientation::Degrees90)
        .unwrap();
    assert!(
        matches!(hd.sampling, PreviewSamplingMode::AreaBox { .. }),
        "{:?}",
        hd.sampling
    );
}

#[test]
fn every_sensor_file_and_mode_gets_an_area_inside_the_sensor_that_contains_the_one_to_one_window() {
    let sensors = [
        ("основная 4096x3072", PixelSize::new(4096, 3072)),
        ("ширик 4000x3000", PixelSize::new(4000, 3000)),
        ("фронталка 2304x1728", PixelSize::new(2304, 1728)),
    ];
    let files = [(3840, 2160), (1920, 1080), (1280, 720)];
    let modes = [
        (StabilizationMode::Off, HorizonBehavior::Disabled),
        (StabilizationMode::Standard, HorizonBehavior::Disabled),
        (StabilizationMode::Action, HorizonBehavior::Disabled),
        (StabilizationMode::Horizon, HorizonBehavior::Leveling),
        (StabilizationMode::Horizon, HorizonBehavior::Full360Lock),
    ];
    for (label, sensor) in sensors {
        for file in files {
            for (mode, horizon) in modes {
                let valid = valid_of(sensor);
                let area = area(mode, horizon, file);
                let plan = area.plan(valid, SensorOrientation::Degrees90).expect("план");
                // Обработанная область лежит внутри сенсора, а прочитанный план — внутри полезной области.
                assert!(plan.fits_within_crop(valid), "{label} {file:?} {mode:?}");
                let (processed_w, processed_h) = processed_px(&plan);
                // Окно файла (1.0×) после уменьшения до шумодава умещается в обработанные пиксели 1:1:
                // обработанная ширина не меньше ширины окна, поделённой на шаг уменьшения.
                let field = area.field(sensor);
                let scale = field.sensor_px_per_file_px(PixelSize::new(file.0, file.1)).max(1.0);
                let scale = if scale <= 1.25 { 1.0 } else { scale };
                assert!(
                    f64::from(processed_w) * scale + 4.0 >= f64::from(field.window_width_px()),
                    "{label} {file:?} {mode:?}: обработанная ширина {processed_w} меньше окна {}",
                    field.window_width_px()
                );
                assert!(processed_h > 0);
                println!(
                    "таблица {label} | файл {}x{} | {mode:?}/{horizon:?} -> {processed_w}x{processed_h} ({:.2}x файла, {:?})",
                    file.0,
                    file.1,
                    f64::from(processed_w) * f64::from(processed_h) / (f64::from(file.0) * f64::from(file.1)),
                    plan.sampling
                );
            }
        }
    }
}

/// Область цепочки `QuickTake` (кадр фото 4:3 и 1:1) относительно прежней политики «весь сенсор»: 4:3 — тот же размер,
/// 1:1 — уже по ширине (окно `3072×3072` + кайма вместо `4096×3072`), по высоте тот же.
#[test]
fn quicktake_photo_frame_area_matches_the_old_area_for_4_3_and_is_narrower_for_1_1() {
    let old_area = |chain: (u32, u32)| {
        let plan = PreviewGridPlan::resolve(
            valid_of(MAIN),
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoWarp {
                target_extent: vk::Extent2D {
                    width: chain.0,
                    height: chain.1,
                },
                stab_margin_cells: vk::Extent2D { width: 64, height: 456 },
            },
        )
        .expect("старый план");
        processed_px(&plan)
    };
    for (mode, horizon) in [
        (StabilizationMode::Off, HorizonBehavior::Disabled),
        (StabilizationMode::Standard, HorizonBehavior::Disabled),
    ] {
        let new_area = |chain: (u32, u32)| {
            let plan = area(mode, horizon, chain)
                .plan(valid_of(MAIN), SensorOrientation::Degrees90)
                .expect("план");
            processed_px(&plan)
        };
        assert_eq!(new_area((3840, 2880)), old_area((3840, 2880)), "4:3 {mode:?}");
        assert_eq!(
            old_area((3840, 3840)),
            (4096, 3072),
            "1:1 прежняя область — весь сенсор"
        );
        assert_eq!(new_area((3840, 3840)), (3136, 3072), "1:1 {mode:?}");
    }
}

/// Смена объектива и возврат: поле зависит только от сенсора и режима (чистая функция), без памяти о прошлом объективе
/// и без зума в аргументах — поэтому шаги зума не меняют план и не пересоздают шумодав.
#[test]
fn lens_switch_round_trip_gives_the_same_plans_and_the_plan_has_no_zoom_input() {
    let request = area(StabilizationMode::Standard, HorizonBehavior::Disabled, (3840, 2160));
    let main = request
        .plan(valid_of(MAIN), SensorOrientation::Degrees90)
        .expect("основная");
    let ultrawide = request
        .plan(valid_of(PixelSize::new(4000, 3000)), SensorOrientation::Degrees90)
        .expect("ширик");
    let main_again = request
        .plan(valid_of(MAIN), SensorOrientation::Degrees90)
        .expect("основная ещё раз");
    assert_eq!(main, main_again, "возврат на основную даёт тот же план");
    assert_ne!(processed_px(&main), processed_px(&ultrawide), "у ширика своё поле");
    assert_eq!(processed_px(&ultrawide), (4000, 2444));
}

/// Таблица `4K` по частоте кадров (решение владельца 10.12.2026): на `50/60 к/с` без стабилизации область — окно ровно
/// в пиксели файла плюс кайма `8` px (`3856×2176`, `1.01×` файла), на `24/30 к/с` — как раньше (`4096×2368`).
/// `Standard` и `Action` на `50/60` не растут и не сужаются. План на `50/60` — `Native1x1`, без ресэмплинга.
#[test]
fn four_k_area_table_by_frame_rate() {
    // (режим, обработанные px на 24/30, обработанные px на 50/60)
    let rows = [
        (StabilizationMode::Off, (4096, 2368), (3856, 2176)),
        (StabilizationMode::Standard, (4096, 2502), (4096, 2502)),
        (StabilizationMode::Action, (4096, 2642), (4096, 2642)),
    ];
    for (mode, expected_full, expected_exact) in rows {
        let full = framed_area(mode, FramingPolicy::FullFieldOfView)
            .plan(valid_of(MAIN), SensorOrientation::Degrees90)
            .expect("план 24/30");
        let exact = framed_area(mode, FramingPolicy::SensorPixelExact)
            .plan(valid_of(MAIN), SensorOrientation::Degrees90)
            .expect("план 50/60");
        assert_eq!(processed_px(&full), expected_full, "{mode:?} 24/30");
        assert_eq!(processed_px(&exact), expected_exact, "{mode:?} 50/60");
        assert_eq!(
            exact.sampling,
            PreviewSamplingMode::Native1x1,
            "{mode:?}: 4K читается 1:1"
        );
        let ratio = f64::from(expected_exact.0) * f64::from(expected_exact.1) / (3840.0 * 2160.0);
        println!(
            "таблица 4K: {mode:?} 24/30 {}x{} | 50/60 {}x{} ({ratio:.3}x файла)",
            expected_full.0, expected_full.1, expected_exact.0, expected_exact.1
        );
    }
}

/// Поле «точки в точку» без стабилизации центрировано в полезной области и содержит окно `3840×2160` целиком с
/// каймой не меньше `8` px с каждой стороны: окно файла из `FramingPolicy::window_in` лежит внутри поля плана.
#[test]
fn exact_framing_field_contains_the_unit_window_with_the_guard() {
    let valid_area = valid_of(MAIN);
    let plan = framed_area(StabilizationMode::Off, FramingPolicy::SensorPixelExact)
        .plan(valid_area, SensorOrientation::Degrees90)
        .expect("план");
    let field = plan.source_crop;
    let crop = PixelRect {
        left: 0,
        top: 362,
        size: PixelSize::new(4096, 2304),
    };
    let window = FramingPolicy::SensorPixelExact.window_in(crop, valid_area, PixelSize::new(3840, 2160));
    assert_eq!(window.size, PixelSize::new(3840, 2160));
    let (left, top) = (window.left - field.left, window.top - field.top);
    let right = (field.left + field.size.width) - (window.left + window.size.width);
    let bottom = (field.top + field.size.height) - (window.top + window.size.height);
    assert!(
        left >= 8 && top >= 8 && right >= 8 && bottom >= 8,
        "кайма вокруг окна: {left}/{top}/{right}/{bottom} px, поле {field:?}, окно {window:?}"
    );
}
