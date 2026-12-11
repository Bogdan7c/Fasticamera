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

fn zoomed_plan(
    valid_area: PixelRect,
    target: (u32, u32),
    field: PixelRect,
    step: f64,
    capacity: (u32, u32),
) -> Result<PreviewGridPlan, ViewfinderError> {
    PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoFieldZoomed {
            target_extent: vk::Extent2D {
                width: target.0,
                height: target.1,
            },
            field,
            step: ReadStep::from_sensor_px_per_file_px(step).unwrap(),
            capacity_cells: vk::Extent2D {
                width: capacity.0,
                height: capacity.1,
            },
        },
    )
}

/// «Чёткий» план 1080p на зуме 2×: поле вокруг смещённого окна (не по центру), шаг 1.1, ёмкость широкого плана
/// (960×555 ячеек) остаётся — буферы не пересоздаются, а выход не больше ёмкости.
#[test]
fn zoomed_plan_reads_an_off_center_field_at_the_requested_step_inside_the_wide_capacity() {
    let valid_area = valid(4096, 3072);
    let field = PixelRect {
        left: 1030,
        top: 880,
        size: PixelSize::new(2112, 1216),
    };
    let plan = zoomed_plan(valid_area, (1920, 1080), field, 1.1, (960, 555)).unwrap();
    let PreviewSamplingMode::AreaBox { scale_x, scale_y } = plan.sampling else {
        panic!("шаг 1.1 читается AreaBox, получено {:?}", plan.sampling);
    };
    assert!(
        (scale_x - 1.1).abs() < 0.01 && (scale_y - 1.1).abs() < 0.01,
        "{scale_x} {scale_y}"
    );
    assert!(
        plan.output_cells.width <= 960 && plan.output_cells.height <= 555,
        "{:?}",
        plan.output_cells
    );
    assert_eq!(
        plan.capacity_cells,
        vk::Extent2D {
            width: 960,
            height: 555
        }
    );
    assert!(matches!(
        plan.isp_geometry.allocation,
        OutputAllocation::ReserveForCrop(size) if size == PixelSize::new(1920, 1110)
    ));
    // Прочитанная область — внутри полезной и покрывает поле (с точностью до округления виртуальной сетки).
    assert!(plan.fits_within_crop(valid_area));
    assert!(plan.source_crop.left.abs_diff(field.left) <= 4 && plan.source_crop.top.abs_diff(field.top) <= 4);
    assert_eq!(plan.source_crop.size, field.size);
}

/// Шаг ровно 1.0 — чтение 1:1 (`Native1x1`), поле как есть, ёмкость та же.
#[test]
fn zoomed_plan_at_unit_step_is_native_with_the_wide_capacity() {
    let valid_area = valid(4096, 3072);
    let field = PixelRect {
        left: 100,
        top: 200,
        size: PixelSize::new(2000, 1200),
    };
    let plan = zoomed_plan(valid_area, (1920, 1080), field, 1.0, (1024, 640)).unwrap();
    assert_eq!(plan.sampling, PreviewSamplingMode::Native1x1);
    assert_eq!(
        plan.output_cells,
        vk::Extent2D {
            width: 1000,
            height: 600
        }
    );
    assert_eq!(
        plan.capacity_cells,
        vk::Extent2D {
            width: 1024,
            height: 640
        }
    );
    assert_eq!(plan.source_crop, field);
}

/// Ошибки не молчат: поле вне полезной области, нечётный отступ, 1:1 не влезает в ёмкость.
#[test]
fn zoomed_plan_rejects_a_field_outside_the_area_an_odd_origin_and_an_overflowing_capacity() {
    let valid_area = valid(4096, 3072);
    let outside = PixelRect {
        left: 3000,
        top: 0,
        size: PixelSize::new(2000, 1000),
    };
    assert!(zoomed_plan(valid_area, (1920, 1080), outside, 1.1, (960, 555)).is_err());
    let odd = PixelRect {
        left: 101,
        top: 0,
        size: PixelSize::new(2000, 1000),
    };
    assert!(zoomed_plan(valid_area, (1920, 1080), odd, 1.1, (960, 555)).is_err());
    let big = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(2400, 1400),
    };
    assert!(zoomed_plan(valid_area, (1920, 1080), big, 1.0, (960, 555)).is_err());
}

/// Шаг строится из пикселей сенсора на пиксель файла: не меньше 1.0, округление до тысячных, не-число — `None`.
#[test]
fn read_step_clamps_to_one_and_rejects_non_numbers() {
    assert_eq!(ReadStep::from_sensor_px_per_file_px(0.5), Some(ReadStep::ONE));
    assert_eq!(ReadStep::from_sensor_px_per_file_px(1.0674), Some(ReadStep(1067)));
    assert!(
        (ReadStep::from_sensor_px_per_file_px(2.1333)
            .unwrap()
            .sensor_px_per_file_px()
            - 2.133)
            .abs()
            < 1e-9
    );
    assert_eq!(ReadStep::from_sensor_px_per_file_px(f64::NAN), None);
    assert_eq!(ReadStep::from_sensor_px_per_file_px(f64::INFINITY), None);
}

/// Соответствие плоскости сенсору: у `AreaBox` — точные начало и шаг, с которыми передний проход читает сенсор (а не
/// округлённая «виртуальная» область), у `1:1` — `Native`.
#[test]
fn the_plane_mapping_names_the_exact_read_origin_and_step_of_the_plan() {
    use crate::plane_mapping::{PlaneMapping, ReducedPlane};

    let valid_area = valid(4096, 3072);
    let field = PixelRect {
        left: 1030,
        top: 880,
        size: PixelSize::new(2112, 1216),
    };
    let plan = zoomed_plan(valid_area, (1920, 1080), field, 1.1, (960, 555)).unwrap();
    let PreviewSamplingMode::AreaBox { scale_x, scale_y } = plan.sampling else {
        panic!("шаг 1.1 читается AreaBox, получено {:?}", plan.sampling);
    };
    let PlaneMapping::Reduced(ReducedPlane {
        sensor_valid_size,
        origin_px,
        sensor_px_per_plane_px,
    }) = plan.plane_mapping(valid_area)
    else {
        panic!("уменьшенная плоскость обязана назвать своё соответствие");
    };
    assert_eq!(sensor_valid_size, valid_area.size);
    assert_eq!(
        origin_px,
        (
            (plan.source_crop.left - valid_area.left) as f32,
            (plan.source_crop.top - valid_area.top) as f32
        )
    );
    assert_eq!(sensor_px_per_plane_px, (scale_x, scale_y));

    // Зачем оно нужно: положение, которое получилось бы из «виртуальной» области, уходит от настоящего начала поля.
    let virtual_valid = plan.isp_geometry.valid_area.size;
    let virtual_origin_on_sensor = f64::from(plan.cell_image_origin_in_valid.x) * f64::from(valid_area.size.width)
        / f64::from(virtual_valid.width);
    let exact_origin = f64::from(origin_px.0);
    assert!(
        (virtual_origin_on_sensor - exact_origin).abs() > 0.5,
        "виртуальное начало {virtual_origin_on_sensor} почти совпало с настоящим {exact_origin}: пример не показывает ошибку"
    );

    // Шаг 1:1 — плоскость `Native`: у неё нет ни начала, ни шага для уточнения.
    let native_field = PixelRect {
        size: PixelSize::new(1920, 1080),
        ..field
    };
    let native = zoomed_plan(valid_area, (1920, 1080), native_field, 1.0, (960, 555)).unwrap();
    assert_eq!(native.plane_mapping(valid_area), PlaneMapping::Native);
}
