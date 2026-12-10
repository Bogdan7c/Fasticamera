//! GPU-тесты области обработки видео (`PreviewResolutionPolicy::VideoField`, сессия `11a`, пакет `P1`):
//! кадр файла, который строит `VideoFastIsp` по узкому полю режима, совпадает с кадром по всему сенсору, пока окно
//! лежит внутри поля — для окна 1:1 (`Native1x1`, 4K) и для окна, уменьшенного до шумодава (`AreaBox`, 1080p/720p).
//! Контрольный случай: окно, вышедшее за поле, даёт другой кадр (значит, тест на самом деле смотрит на край поля).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_support;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::demosaic::DemosaicMethod;
use isp_model::image::DisplayGamut;
use isp_model::params::IspParams;
use isp_vulkan::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{SceneContent, synthesize_raw10};
use isp_vulkan::video::{
    VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode, VideoTimingCollect, VideoWarpGrid,
    VideoWarpInput,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry,
};
use saturation_support::quality_params;
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};

/// Сенсор теста (кратно 4×2, как RAW10).
const SENSOR: PixelSize = PixelSize::new(320, 240);
/// Поле режима: окно 128×72 плюс кайма 16 px с каждой стороны по обеим осям.
const FIELD: PixelSize = PixelSize::new(160, 104);
/// Окно файла в пикселях сенсора (при `1.0×`, вписанный 16:9).
const WINDOW: PixelSize = PixelSize::new(128, 72);
/// Допуск между кадрами в кодах 10 бит: у обоих планов одни и те же пиксели, расхождение — только округление
/// на границе кода (наблюдается ≤ 1 код на единицах пикселей).
const MAX_CODE_DIFFERENCE: f32 = 1.5;

/// Окно файла: центр (в пикселях сенсора), поворот и множитель размера окна.
#[derive(Clone, Copy)]
struct WindowPlacement {
    center_x: f32,
    center_y: f32,
    roll_deg: f32,
}

/// Сетка варпа, ведущая выход `0..1` в окно файла на сенсоре (узлы — доли полезной области).
fn grid_for(placement: WindowPlacement) -> VideoWarpGrid {
    grid_for_window(placement, WINDOW)
}

/// Сетка варпа для окна `window` пикселей сенсора (зум — окно меньше `WINDOW`).
fn grid_for_window(placement: WindowPlacement, window: PixelSize) -> VideoWarpGrid {
    let (cols, rows) = (9_u32, 9_u32);
    let (sin, cos) = placement.roll_deg.to_radians().sin_cos();
    let mut nodes = Vec::with_capacity((cols * rows) as usize);
    for row in 0..rows {
        let out_v = row as f32 / (rows - 1) as f32 - 0.5;
        for col in 0..cols {
            let out_u = col as f32 / (cols - 1) as f32 - 0.5;
            let (local_x, local_y) = (out_u * window.width as f32, out_v * window.height as f32);
            let sensor_x = placement.center_x + local_x * cos - local_y * sin;
            let sensor_y = placement.center_y + local_x * sin + local_y * cos;
            nodes.push([sensor_x / SENSOR.width as f32, sensor_y / SENSOR.height as f32]);
        }
    }
    VideoWarpGrid::new(cols, rows, nodes).unwrap()
}

fn plan_for(target: vk::Extent2D, field_size: PixelSize) -> PreviewGridPlan {
    PreviewGridPlan::resolve(
        PixelRect {
            left: 0,
            top: 0,
            size: SENSOR,
        },
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoField {
            target_extent: target,
            field_size,
            window_width_px: WINDOW.width,
        },
    )
    .unwrap()
}

/// Кадр файла (RGBA, коды `0..1`) для плана `plan` и сетки `grid`.
fn render_file_frame(
    context: &GpuContext,
    raw: &SyntheticRaw10,
    params: &IspParams,
    plan: &PreviewGridPlan,
    target: vk::Extent2D,
    warp: Option<&VideoWarpGrid>,
) -> Vec<[f32; 4]> {
    let mut front = ViewfinderFrontPass::new(
        context,
        &ViewfinderFrontPassConfig {
            frame_slots: 1,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .unwrap();
    let mut video = VideoFastIsp::new(
        context,
        &VideoFastIspConfig {
            color_mode: VideoTailColorMode::Exact,
            ..VideoFastIspConfig::product(1, target)
        },
    )
    .unwrap();
    // Передний проход получает геометрию настоящего кадра (весь сенсор), как в видеоцепочке продукта: поле плана
    // — это то, что он читает внутри неё; виртуальная геометрия плана нужна только хвосту ISP.
    let full_geometry = ViewfinderGeometry::from_crop(
        PixelRect {
            left: 0,
            top: 0,
            size: SENSOR,
        },
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
    )
    .unwrap();
    let source = raw.source();
    let front_frame = ViewfinderFrontFrame {
        source: &source,
        params,
        geometry: full_geometry,
        awb_mode: FrontPassAwbMode::Skip,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 0,
    };
    let valid_area_size = plan.isp_geometry.valid_area.size;
    run_one_shot_blocking(context, |cb| {
        source.record_acquire_for(context, cb, ConsumerStage::Compute);
        front.record_preview_grid(cb, &front_frame, plan).unwrap();
        let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
            panic!("ожидался CleanedMosaic::Ready");
        };
        let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
            panic!("ожидался CellImageDn");
        };
        // Окно файла в очищенной картинке: с варпом окно задаёт сетка, без варпа (1:1) файл — центральная вырезка
        // картинки поля, ровно как строит окно видеоцепочка продукта (`resolve_video_record_window`).
        let window = match warp {
            Some(_) => VideoRecordWindow {
                valid_area_size,
                output_origin_in_valid: vk::Offset2D { x: 0, y: 0 },
                cell_crop_offset: vk::Offset2D { x: 0, y: 0 },
            },
            None => {
                let clean_cells = CleanedCellImage::cell_extent(cell_img.mosaic_extent());
                let crop_x = ((clean_cells.width - target.width / 2) / 2) as i32;
                let crop_y = ((clean_cells.height - target.height / 2) / 2) as i32;
                let origin = cell_img.origin_in_valid_area();
                VideoRecordWindow {
                    valid_area_size,
                    output_origin_in_valid: vk::Offset2D {
                        x: origin.x + crop_x * 2,
                        y: origin.y + crop_y * 2,
                    },
                    cell_crop_offset: vk::Offset2D { x: crop_x, y: crop_y },
                }
            }
        };
        video
            .record_from_cleaned_mosaic_with_warp(
                cb,
                0,
                cell_img,
                params,
                DisplayColorSpace::Srgb,
                window,
                warp.map_or(VideoWarpInput::None, VideoWarpInput::Grid),
            )
            .unwrap();
        source.record_release_for(context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let _ = front.collect(0).unwrap();
    assert!(matches!(video.collect_slot(0).unwrap(), VideoTimingCollect::Ready(_)));
    read_storage_image_rgba(video.output_image().storage_image(), video.output_image().current_use()).unwrap()
}

/// Наибольшее расхождение двух кадров в кодах 10 бит и число пикселей с расхождением больше допуска.
fn difference(a: &[[f32; 4]], b: &[[f32; 4]]) -> (f32, usize) {
    assert_eq!(a.len(), b.len(), "кадры разного размера");
    let mut max_code = 0.0_f32;
    let mut over_tolerance = 0_usize;
    for (pa, pb) in a.iter().zip(b) {
        let pixel_max = (0..3).map(|c| (pa[c] - pb[c]).abs() * 1023.0).fold(0.0_f32, f32::max);
        max_code = max_code.max(pixel_max);
        if pixel_max > MAX_CODE_DIFFERENCE {
            over_tolerance += 1;
        }
    }
    (max_code, over_tolerance)
}

/// Кадр файла по узкому полю и по всему сенсору для одного окна; возвращает `(по полю, по всему сенсору)`.
fn narrow_and_whole(
    context: &GpuContext,
    raw: &SyntheticRaw10,
    params: &IspParams,
    target: vk::Extent2D,
    placement: WindowPlacement,
) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
    let grid = grid_for(placement);
    let narrow_plan = plan_for(target, FIELD);
    let whole_plan = plan_for(target, SENSOR);
    let narrow = render_file_frame(context, raw, params, &narrow_plan, target, Some(&grid));
    let whole = render_file_frame(context, raw, params, &whole_plan, target, Some(&grid));
    (narrow, whole)
}

fn centered(roll_deg: f32, shift_x: f32, shift_y: f32) -> WindowPlacement {
    WindowPlacement {
        center_x: SENSOR.width as f32 / 2.0 + shift_x,
        center_y: SENSOR.height as f32 / 2.0 + shift_y,
        roll_deg,
    }
}

fn run_equivalence(target: vk::Extent2D, label: &str) {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(SENSOR, SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let mut params = quality_params(DisplayGamut::Srgb);
    // Передний проход видеоцепочки работает только с демозаиком Preview (2×2).
    params.demosaic = DemosaicMethod::Preview;

    // Окна внутри поля: по центру, повёрнутое, и сдвинутое вплотную к краю поля. Запас до края — не меньше ~4 px:
    // передний проход (горячие пиксели, билинейная выборка ячеек) смотрит на соседей, поэтому у самого края поля
    // кадр уже отличается; в продукте от этого защищает кайма `WINDOW_GUARD_CELLS` (32 px).
    let inside = [
        ("по центру", centered(0.0, 0.0, 0.0)),
        ("повёрнуто на 8°", centered(8.0, 0.0, 0.0)),
        ("вплотную к краю поля", centered(8.0, 4.0, 0.0)),
        ("вплотную к краю поля (плоско)", centered(0.0, 12.0, -12.0)),
    ];
    for (case, placement) in inside {
        let (narrow, whole) = narrow_and_whole(&context, &raw, &params, target, placement);
        let (max_code, over_tolerance) = difference(&narrow, &whole);
        println!("{label} / {case}: макс. расхождение {max_code:.3} кода, пикселей сверх допуска {over_tolerance}");
        assert_eq!(
            over_tolerance, 0,
            "{label} / {case}: кадр по узкому полю отличается от кадра по всему сенсору (макс. {max_code:.3} кода)"
        );
    }

    // Контроль: окно, сдвинутое за край поля, обязано дать другой кадр — иначе тест не видит край поля.
    let (narrow, whole) = narrow_and_whole(&context, &raw, &params, target, centered(0.0, 40.0, 0.0));
    let (max_code, over_tolerance) = difference(&narrow, &whole);
    println!("{label} / окно за краем поля: макс. расхождение {max_code:.3} кода, пикселей {over_tolerance}");
    assert!(
        over_tolerance > 0,
        "{label}: окно за краем поля не изменило кадр — тест не проверяет границу поля"
    );

    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "{label}: утечка объектов GPU");
}

#[test]
fn video_field_native_window_matches_whole_sensor_frame_and_differs_outside_the_field() {
    // Окно 128 px на файл 128 px: чтение 1:1 (`Native1x1`, как 4K).
    run_equivalence(vk::Extent2D { width: 128, height: 72 }, "Native1x1");
}

#[test]
fn video_field_area_box_window_matches_whole_sensor_frame_and_differs_outside_the_field() {
    // Окно 128 px на файл 64 px: поле уменьшено до шумодава вдвое (`AreaBox`, как 1080p/720p).
    run_equivalence(vk::Extent2D { width: 64, height: 36 }, "AreaBox");
}

/// План поля `field_size` с окном файла `window_width_px` на сенсоре теста (для проверки каймы окна 1:1).
fn plan_with_field(target: vk::Extent2D, field_size: PixelSize) -> PreviewGridPlan {
    plan_for(target, field_size)
}

/// Кадр файла окна 1:1 БЕЗ варпа (кадрировка «точка в точку»): центральная вырезка поля, без ресэмплинга. Полю с
/// каймой `guard_px` с каждой стороны нужно ровно столько каймы, сколько читает передний проход у края окна:
/// измеряем, при какой кайме кадр равен кадру по всему сенсору.
#[test]
fn video_field_pixel_exact_window_without_warp_matches_whole_sensor_frame_and_needs_only_the_front_pass_reach() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(SENSOR, SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let mut params = quality_params(DisplayGamut::Srgb);
    params.demosaic = DemosaicMethod::Preview;
    // Файл = окно 1:1: 128×72 пикселя сенсора по центру.
    let target = vk::Extent2D { width: 128, height: 72 };
    let whole = render_file_frame(&context, &raw, &params, &plan_with_field(target, SENSOR), target, None);

    let mut first_exact_guard = None;
    for guard_px in [0_u32, 2, 4, 6, 8, 12, 16] {
        let field = PixelSize::new(WINDOW.width + 2 * guard_px, WINDOW.height + 2 * guard_px);
        let narrow = render_file_frame(&context, &raw, &params, &plan_with_field(target, field), target, None);
        let (max_code, over_tolerance) = difference(&narrow, &whole);
        println!("кайма {guard_px} px: макс. расхождение {max_code:.3} кода, пикселей сверх допуска {over_tolerance}");
        if over_tolerance == 0 && first_exact_guard.is_none() {
            first_exact_guard = Some(guard_px);
        }
    }
    let first_exact_guard =
        first_exact_guard.expect("кадр должен совпасть с кадром по всему сенсору при какой-то кайме");
    println!("наименьшая кайма, при которой кадр равен кадру по всему сенсору: {first_exact_guard} px");
    assert!(
        first_exact_guard <= 8,
        "переднему проходу у края окна хватает каймы до 8 px, получилось {first_exact_guard}"
    );
    assert!(
        first_exact_guard > 0,
        "без каймы у края окна кадр обязан отличаться (иначе тест не кусается)"
    );
    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утечка объектов GPU");
}

// ---------------------------------------------------------------------------------------------------------------
// Чёткий зум (сессия 11a, пакет P1b): план «чёткого» зума читает вокруг приближенного окна 1:1, широкий — растягивает.
// ---------------------------------------------------------------------------------------------------------------

/// Файл «1080p-подобный»: окно `1.0×` (128 px) ложится на него с шагом 2.0, а при зуме `2×` окно — 64 px.
const ZOOM_FILE: vk::Extent2D = vk::Extent2D { width: 64, height: 36 };
/// Окно при зуме `2×` в пикселях сенсора.
const ZOOMED_WINDOW: PixelSize = PixelSize::new(64, 36);

fn sensor_area() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: SENSOR,
    }
}

fn plan_with(policy: PreviewResolutionPolicy) -> PreviewGridPlan {
    PreviewGridPlan::resolve(
        sensor_area(),
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        policy,
    )
    .unwrap()
}

/// Широкий план: поле — весь сенсор, окно `1.0×` (128 px) на файл 64 px — шаг 2.0 (как `1080p`).
fn wide_plan() -> PreviewGridPlan {
    plan_with(PreviewResolutionPolicy::VideoField {
        target_extent: ZOOM_FILE,
        field_size: SENSOR,
        window_width_px: WINDOW.width,
    })
}

/// Чёткий план зума `2×`: поле вокруг окна 64×36 (кайма 16 px), шаг 1.0, ёмкость — ёмкость широкого плана.
fn sharp_plan(center: (f32, f32), step: f64) -> PreviewGridPlan {
    let field = PixelSize::new(ZOOMED_WINDOW.width + 32, ZOOMED_WINDOW.height + 32);
    let left = ((center.0 - field.width as f32 / 2.0).round() as u32) & !1;
    let top = ((center.1 - field.height as f32 / 2.0).round() as u32) & !1;
    plan_with(PreviewResolutionPolicy::VideoFieldZoomed {
        target_extent: ZOOM_FILE,
        field: PixelRect { left, top, size: field },
        step: isp_vulkan::viewfinder::ReadStep::from_sensor_px_per_file_px(step).unwrap(),
        capacity_cells: wide_plan().capacity_cells,
    })
}

/// Эталон «окно сенсора 1:1»: весь сенсор читается 1:1 (окно 64 px на файл 64 px), без уменьшения и растяжения.
fn reference_plan() -> PreviewGridPlan {
    plan_with(PreviewResolutionPolicy::VideoField {
        target_extent: ZOOM_FILE,
        field_size: SENSOR,
        window_width_px: ZOOMED_WINDOW.width,
    })
}

/// Среднее квадратичное расхождение двух кадров в кодах 10 бит по зелёному каналу.
fn mean_squared_code_error(a: &[[f32; 4]], b: &[[f32; 4]]) -> f32 {
    let sum: f32 = a.iter().zip(b).map(|(pa, pb)| ((pa[1] - pb[1]) * 1023.0).powi(2)).sum();
    sum / a.len() as f32
}

/// Резкость при зуме `2×`: кадр чёткого плана совпадает с эталоном «окно сенсора 1:1» в допуске, а широкий (читал
/// с шагом 2.0 и растянул окно вдвое) заметно мягче — расхождение с эталоном втрое больше. Без кода чёткого плана
/// (если план зума читает с шагом широкого) тест падает на второй проверке.
#[test]
fn sharp_zoom_plan_matches_the_one_to_one_window_and_the_wide_plan_is_visibly_softer() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(SENSOR, SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let mut params = quality_params(DisplayGamut::Srgb);
    params.demosaic = DemosaicMethod::Preview;

    let center = (SENSOR.width as f32 / 2.0 + 10.0, SENSOR.height as f32 / 2.0 - 6.0);
    let grid = grid_for_window(
        WindowPlacement {
            center_x: center.0,
            center_y: center.1,
            roll_deg: 0.0,
        },
        ZOOMED_WINDOW,
    );
    let reference = render_file_frame(&context, &raw, &params, &reference_plan(), ZOOM_FILE, Some(&grid));
    let sharp = render_file_frame(
        &context,
        &raw,
        &params,
        &sharp_plan(center, 1.0),
        ZOOM_FILE,
        Some(&grid),
    );
    let wide = render_file_frame(&context, &raw, &params, &wide_plan(), ZOOM_FILE, Some(&grid));

    let (sharp_max, sharp_over) = difference(&sharp, &reference);
    let sharp_error = mean_squared_code_error(&sharp, &reference);
    let wide_error = mean_squared_code_error(&wide, &reference);
    println!(
        "чёткий против эталона: макс. {sharp_max:.3} кода, пикселей сверх допуска {sharp_over}, СКО² {sharp_error:.3}; \
         широкий против эталона: СКО² {wide_error:.3}"
    );
    assert_eq!(
        sharp_over, 0,
        "чёткий план обязан дать кадр эталона «окно 1:1» (макс. {sharp_max:.3} кода)"
    );
    assert!(
        wide_error > 3.0 * sharp_error.max(0.01) && wide_error > 4.0,
        "широкий план не мягче чёткого: СКО² широкого {wide_error:.3}, чёткого {sharp_error:.3} — тест не кусается"
    );
    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утечка объектов GPU");
}

/// Размытие рамкой радиуса `radius` по зелёному каналу: выравнивает резкость мягкого и резкого кадров, чтобы поиск
/// сдвига сравнивал положение крупных деталей, а не их зернистость (резкий кадр хранит шум, мягкий его усреднил).
fn box_blur_green(image: &[[f32; 4]], width: usize, height: usize, radius: usize) -> Vec<[f32; 4]> {
    let mut blurred = vec![[0.0_f32; 4]; width * height];
    for y in 0..height {
        for x in 0..width {
            let (mut sum, mut count) = (0.0_f32, 0.0_f32);
            for yy in y.saturating_sub(radius)..=(y + radius).min(height - 1) {
                for xx in x.saturating_sub(radius)..=(x + radius).min(width - 1) {
                    sum += image[yy * width + xx][1];
                    count += 1.0;
                }
            }
            blurred[y * width + x][1] = sum / count;
        }
    }
    blurred
}

/// Лучший сдвиг кадра `moved` относительно `fixed` (пиксели файла, по `x` и `y`) минимумом квадрата разности по
/// зелёному каналу; сдвиг берётся билинейно в долях `0.25`. Нужен, чтобы сравнить положение картинки у мягкого
/// и резкого кадров, не требуя их попиксельного совпадения.
fn best_shift(fixed: &[[f32; 4]], moved: &[[f32; 4]], width: usize, height: usize) -> (f32, f32) {
    let sample = |image: &[[f32; 4]], x: f32, y: f32| -> f32 {
        let (x, y) = (x.clamp(0.0, width as f32 - 1.001), y.clamp(0.0, height as f32 - 1.001));
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |xx: usize, yy: usize| image[yy * width + xx][1];
        at(x0, y0) * (1.0 - fx) * (1.0 - fy)
            + at(x0 + 1, y0) * fx * (1.0 - fy)
            + at(x0, y0 + 1) * (1.0 - fx) * fy
            + at(x0 + 1, y0 + 1) * fx * fy
    };
    let mut best = (f32::MAX, (0.0, 0.0));
    for step_y in -8..=8 {
        for step_x in -8..=8 {
            let (shift_x, shift_y) = (step_x as f32 * 0.25, step_y as f32 * 0.25);
            let mut error = 0.0_f32;
            for y in 4..height - 4 {
                for x in 4..width - 4 {
                    let difference = fixed[y * width + x][1] - sample(moved, x as f32 + shift_x, y as f32 + shift_y);
                    error += difference * difference;
                }
            }
            if error < best.0 {
                best = (error, (shift_x, shift_y));
            }
        }
    }
    best.1
}

/// Угол обзора при смене плана не меняется: картинка широкого и чёткого кадров лежит на одном месте (сдвиг лучшего
/// совмещения после выравнивания резкости — не больше `0.5` пикселя файла по обеим осям) в нескольких положениях окна,
/// в том числе смещённом от центра сенсора (оптическая ось).
#[test]
fn switching_between_the_wide_and_the_sharp_plan_keeps_the_field_of_view() {
    let Some(context) = gpu_context_or_skip() else { return };
    let frame = synthesize_raw10(SENSOR, SceneContent::Natural { seed: 1 }, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let mut params = quality_params(DisplayGamut::Srgb);
    params.demosaic = DemosaicMethod::Preview;
    let (width, height) = (ZOOM_FILE.width as usize, ZOOM_FILE.height as usize);
    let sensor_center = (SENSOR.width as f32 / 2.0, SENSOR.height as f32 / 2.0);
    for (name, offset) in [
        ("по центру", (0.0, 0.0)),
        ("выше и правее центра", (8.0, -12.0)),
        ("ниже и левее центра", (-4.0, 10.0)),
        ("далеко от центра", (16.0, 14.0)),
    ] {
        let center = (sensor_center.0 + offset.0, sensor_center.1 + offset.1);
        let grid = grid_for_window(
            WindowPlacement {
                center_x: center.0,
                center_y: center.1,
                roll_deg: 0.0,
            },
            ZOOMED_WINDOW,
        );
        let wide = render_file_frame(&context, &raw, &params, &wide_plan(), ZOOM_FILE, Some(&grid));
        let sharp = render_file_frame(
            &context,
            &raw,
            &params,
            &sharp_plan(center, 1.0),
            ZOOM_FILE,
            Some(&grid),
        );
        let (wide, sharp) = (
            box_blur_green(&wide, width, height, 2),
            box_blur_green(&sharp, width, height, 2),
        );
        let (shift_x, shift_y) = best_shift(&sharp, &wide, width, height);
        println!("{name}: сдвиг широкого относительно чёткого ({shift_x}, {shift_y}) px файла");
        assert!(
            shift_x.abs() <= 0.5 && shift_y.abs() <= 0.5,
            "{name}: угол обзора сместился на ({shift_x}, {shift_y}) px файла при смене плана"
        );
    }
    drop(raw);
    assert_no_validation_errors(&context);
}
