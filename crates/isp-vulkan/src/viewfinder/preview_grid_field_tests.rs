//! Сетки поля обработки видео: размеры, режим чтения и согласованность виртуальной геометрии.

use camera_contract::viewfinder_crop::ViewfinderCrop;

use super::*;
use crate::viewfinder::preview_grid::PreviewResolutionPolicy;

fn valid(width: u32, height: u32) -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(width, height),
    }
}

fn plan_for(
    valid_area: PixelRect,
    target: (u32, u32),
    field: (u32, u32),
    window_width_px: u32,
) -> Result<PreviewGridPlan, ViewfinderError> {
    PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoField {
            target_extent: vk::Extent2D {
                width: target.0,
                height: target.1,
            },
            field_size: PixelSize::new(field.0, field.1),
            window_width_px,
        },
    )
}

#[test]
fn four_k_field_is_read_one_to_one_and_centered() {
    let valid_area = valid(4096, 3072);
    let plan = plan_for(valid_area, (3840, 2160), (4096, 2502), 3793).unwrap();
    assert_eq!(plan.sampling, PreviewSamplingMode::Native1x1);
    assert_eq!(
        plan.output_cells,
        vk::Extent2D {
            width: 2048,
            height: 1251
        }
    );
    assert_eq!(plan.capacity_cells, plan.output_cells);
    // Поле по центру: (3072 − 2502) / 2 = 285 → 284 (кратно ячейке 2×2).
    assert_eq!(
        plan.source_crop,
        PixelRect {
            left: 0,
            top: 284,
            size: PixelSize::new(4096, 2502)
        }
    );
    assert_eq!(plan.cell_image_origin_in_valid, vk::Offset2D { x: 0, y: 284 });
    assert!(plan.fits_within_crop(valid_area));
    assert!((plan.noise_averaging_factor - 1.0).abs() < 1e-9);
}

#[test]
fn full_hd_field_is_shrunk_before_the_denoiser_so_the_window_lands_one_to_one() {
    let valid_area = valid(4096, 3072);
    // Окно Off — 4096 px на файл 1920: уменьшение в 2.133 раза; поле 4096×2368 даёт 960×555 ячеек (1920×1110 px).
    let plan = plan_for(valid_area, (1920, 1080), (4096, 2368), 4096).unwrap();
    let PreviewSamplingMode::AreaBox { scale_x, scale_y } = plan.sampling else {
        panic!("1080p обязан читаться уменьшением, а не 1:1: {:?}", plan.sampling);
    };
    assert!((f64::from(scale_x) - 4096.0 / 1920.0).abs() < 0.01, "scale_x {scale_x}");
    assert!((scale_x - scale_y).abs() < 0.01, "изотропность: {scale_x} vs {scale_y}");
    assert_eq!(
        plan.output_cells,
        vk::Extent2D {
            width: 960,
            height: 555
        }
    );
    assert!(
        plan.noise_averaging_factor > 4.0,
        "K_eff = {}",
        plan.noise_averaging_factor
    );
    assert!(plan.fits_within_crop(valid_area));
    // Прочитанная область — поле (± ячейка округления), а не весь сенсор.
    assert_eq!(plan.source_crop.size, PixelSize::new(4096, 2368));
    assert!(
        (i64::from(plan.source_crop.top) - 352).abs() <= 4,
        "top {}",
        plan.source_crop.top
    );
    // Виртуальное кадрирование лежит внутри виртуальной области.
    let virt_valid = plan.isp_geometry.valid_area.size;
    let virt_crop = plan.isp_geometry.crop;
    assert!(virt_crop.left + virt_crop.size.width <= virt_valid.width);
    assert!(virt_crop.top + virt_crop.size.height <= virt_valid.height);
}

#[test]
fn camera_smaller_than_the_file_reads_its_window_one_to_one() {
    // Фронталка 2304×1728 под файл 4K: окно 2304 px меньше файла, уменьшать нечего.
    let valid_area = valid(2304, 1728);
    let plan = plan_for(valid_area, (3840, 2160), (2304, 1360), 2304).unwrap();
    assert_eq!(plan.sampling, PreviewSamplingMode::Native1x1);
    assert_eq!(
        plan.output_cells,
        vk::Extent2D {
            width: 1152,
            height: 680
        }
    );
}

#[test]
fn field_plan_does_not_depend_on_digital_zoom() {
    // Зум — окно внутри поля, а не часть плана: шаги зума не меняют ни поле, ни размер выхода шумодава.
    let valid_area = valid(4096, 3072);
    let at = |zoom: f32| {
        PreviewGridPlan::resolve(
            valid_area,
            &ViewfinderCrop {
                zoom: camera_contract::viewfinder_crop::ZoomFactor::new(zoom).unwrap(),
                ..ViewfinderCrop::FULL_SENSOR
            },
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoField {
                target_extent: vk::Extent2D {
                    width: 1920,
                    height: 1080,
                },
                field_size: PixelSize::new(4096, 2502),
                window_width_px: 3793,
            },
        )
        .unwrap()
    };
    assert_eq!(at(1.0), at(1.0001));
    assert_eq!(at(1.0), at(3.0));
}

#[test]
fn invalid_inputs_are_rejected_with_a_reason() {
    let valid_area = valid(4096, 3072);
    assert!(matches!(
        plan_for(valid_area, (3840, 2160), (4098, 2502), 3793),
        Err(ViewfinderError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        plan_for(valid_area, (3840, 2160), (4096, 2501), 3793),
        Err(ViewfinderError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        plan_for(valid_area, (0, 2160), (4096, 2502), 3793),
        Err(ViewfinderError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        plan_for(valid_area, (3840, 2160), (4096, 2502), 0),
        Err(ViewfinderError::InvalidGeometry { .. })
    ));
}
