//! Поворот показа в компоновщике («окно в мир», `display_roll`) на реальном GPU (RADV, полная validation).
//!
//! Что доказывается:
//! * знак: при `θ > 0` образ точки справа от центра оказывается НИЖЕ центра (по часовой стрелке), при `θ < 0` — выше;
//!   ожидаемое положение выведено из геометрии (поворот плоскости на `θ` и вписывающее увеличение), а не из
//!   CPU-эталона, лежащего рядом с шейдером;
//! * зеркало источника на экранный угол не влияет: зеркальная картинка тоже поворачивается по часовой (сторона
//!   маркера — левая, поэтому он уезжает ВВЕРХ);
//! * нулевой угол даёт те же байты, что и окно без поворота (ветка шейдера пропущена);
//! * чёрных углов и цвета рамки нет: источник с яркой рамкой по краю, ни один пиксель результата не принимает её цвет.
//!
//! Источник кодирует свои координаты в цвете (`R = 2·x`, `G = 3·y` в текселях), поэтому по любому пикселю результата
//! видно, какую точку источника он показывает, а положение маркера находится прямым поиском.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале; хелперы вне #[test] clippy не считает тестовым кодом"
)]

mod common;

use ash::vk;
use common::{assert_no_validation_errors, gpu_context_or_skip};
use gpu_vulkan::compositor::{BackgroundColor, CompositeRequest, ImageCompositor, LogicalRect};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::display_roll::DisplayRoll;
use gpu_vulkan::offscreen::{OffscreenTarget, Rgba8Image};
use gpu_vulkan::sampled_texture::{SampledTexture, TextureDesc, TextureFormat};
use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};
use gpu_vulkan::test_pattern::SurfaceTransform;

/// Цвет рамки источника (ярко-пурпурный): внутри кодирующие цвета, у которых синий канал постоянный и малый.
const BORDER: [u8; 4] = [255, 0, 255, 255];
/// Синий канал внутри источника: далеко от рамки.
const INTERIOR_BLUE: u8 = 90;

/// Источник `width×height`: внутри `R = 2x`, `G = 3y` (текселя), по краю рамка в 1 тексель.
fn coordinate_source(context: &GpuContext, width: u32, height: u32) -> SampledTexture {
    let mut texels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let on_border = x == 0 || y == 0 || x == width - 1 || y == height - 1;
            if on_border {
                texels.extend(BORDER);
            } else {
                texels.extend([(x * 2) as u8, (y * 3) as u8, INTERIOR_BLUE, 255]);
            }
        }
    }
    SampledTexture::upload(
        context,
        &TextureDesc {
            extent: vk::Extent2D { width, height },
            format: TextureFormat::Rgba8Unorm,
            label: "display-roll-source",
        },
        &texels,
    )
    .unwrap()
}

/// Компоновка окна `window` источника на цель `target_size` (назначение — вся цель, поворот дисплея нулевой).
fn compose(
    context: &GpuContext,
    compositor: &mut ImageCompositor,
    source: &SampledTexture,
    window: &SourceWindow,
    target_size: (u32, u32),
) -> Rgba8Image {
    // Слот один: набор дескрипторов можно переписывать только после fence (render блокирующий).
    compositor.release_slot_after_fence(0).unwrap();
    let mut target = OffscreenTarget::new(context, target_size.0, target_size.1).unwrap();
    target
        .render(|command_buffer, pattern_target| {
            compositor.record_windowed(
                command_buffer,
                pattern_target,
                &CompositeRequest {
                    source: source.sampled_view(),
                    transform: SurfaceTransform::Identity,
                    destination: LogicalRect::covering(vk::Extent2D {
                        width: target_size.0,
                        height: target_size.1,
                    }),
                    background: BackgroundColor::BLACK,
                    frame_slot: 0,
                },
                window,
            )
        })
        .unwrap();
    target.readback().unwrap()
}

/// Какую точку источника (непрерывные координаты текселей) показывает пиксель результата (по кодирующему цвету).
fn source_point_shown_by(pixel: [u8; 4]) -> [f32; 2] {
    [f32::from(pixel[0]) / 2.0 + 0.5, f32::from(pixel[1]) / 3.0 + 0.5]
}

/// Центр пикселя результата, который показывает точку источника, ближайшую к `wanted` (поиск по всей картинке).
fn locate_marker(image: &Rgba8Image, wanted: [f32; 2]) -> [f32; 2] {
    let mut best = (f32::MAX, [0.0, 0.0]);
    for y in 0..image.height {
        for x in 0..image.width {
            let pixel = image.pixel(x, y).unwrap();
            if pixel[2] != INTERIOR_BLUE {
                continue;
            }
            let shown = source_point_shown_by(pixel);
            let distance = (shown[0] - wanted[0]).powi(2) + (shown[1] - wanted[1]).powi(2);
            if distance < best.0 {
                best = (distance, [x as f32 + 0.5, y as f32 + 0.5]);
            }
        }
    }
    assert!(
        best.0 < 4.0,
        "точка источника {wanted:?} на экране не найдена (лучшее расстояние² {})",
        best.0
    );
    best.1
}

/// Ожидаемое положение маркера по ГЕОМЕТРИИ: смещение маркера от центра (в пикселях назначения) поворачивается на
/// `clockwise_rad` по часовой (ось `y` вниз) и умножается на вписывающее увеличение.
fn geometric_marker_position(
    centre: [f32; 2],
    offset_before_roll: [f32; 2],
    clockwise_rad: f32,
    zoom: f32,
) -> [f32; 2] {
    let (sin, cos) = clockwise_rad.sin_cos();
    [
        centre[0] + zoom * (cos * offset_before_roll[0] - sin * offset_before_roll[1]),
        centre[1] + zoom * (sin * offset_before_roll[0] + cos * offset_before_roll[1]),
    ]
}

fn assert_near(actual: [f32; 2], wanted: [f32; 2], what: &str) {
    assert!(
        (actual[0] - wanted[0]).abs() <= 1.6 && (actual[1] - wanted[1]).abs() <= 1.6,
        "{what}: маркер на {actual:?}, геометрия требует {wanted:?}"
    );
}

#[test]
fn positive_roll_turns_the_picture_clockwise_and_negative_counter_clockwise() {
    let Some(context) = gpu_context_or_skip() else { return };
    {
        let source = coordinate_source(&context, 128, 72);
        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 1).unwrap();
        let content = vk::Extent2D { width: 128, height: 72 };
        let size = (64_u32, 36_u32);
        let centre = [size.0 as f32 / 2.0, size.1 as f32 / 2.0];
        // Маркер: точка источника справа от центра на центральной строке; в пикселях назначения она на 18 правее центра.
        let marker = [100.0, 36.0];
        for degrees in [20.0_f32, -20.0, 5.0] {
            let roll = DisplayRoll::new(degrees.to_radians()).unwrap();
            let window = SourceWindow::of_content(content).with_display_roll(roll);
            let image = compose(&context, &mut compositor, &source, &window, size);
            let found = locate_marker(&image, marker);
            let wanted =
                geometric_marker_position(centre, [18.0, 0.0], degrees.to_radians(), roll.zoom_for(size.0, size.1));
            assert_near(found, wanted, &format!("{degrees}°"));
            // Сама суть знака, без чисел: по часовой — маркер справа от центра ниже центра, против — выше.
            assert!(found[0] > centre[0], "{degrees}°: маркер остаётся справа");
            if degrees > 0.0 {
                assert!(
                    found[1] > centre[1],
                    "{degrees}°: по часовой маркер ниже центра: {found:?}"
                );
            } else {
                assert!(
                    found[1] < centre[1],
                    "{degrees}°: против часовой маркер выше центра: {found:?}"
                );
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn mirror_does_not_flip_the_screen_direction_of_the_roll() {
    let Some(context) = gpu_context_or_skip() else { return };
    {
        let source = coordinate_source(&context, 128, 72);
        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 1).unwrap();
        let content = vk::Extent2D { width: 128, height: 72 };
        let size = (64_u32, 36_u32);
        let centre = [32.0_f32, 18.0];
        let degrees = 20.0_f32;
        let roll = DisplayRoll::new(degrees.to_radians()).unwrap();
        let window = SourceWindow::of_content(content)
            .with_mirror(HorizontalMirror::On)
            .with_display_roll(roll);
        let image = compose(&context, &mut compositor, &source, &window, size);
        // Правая точка источника (100, 36) при зеркале показана СЛЕВА от центра (смещение −18); экранный поворот
        // по часовой уводит левую сторону ВВЕРХ.
        let found = locate_marker(&image, [100.0, 36.0]);
        let wanted = geometric_marker_position(
            centre,
            [-18.0, 0.0],
            degrees.to_radians(),
            roll.zoom_for(size.0, size.1),
        );
        assert_near(found, wanted, "зеркало + поворот");
        assert!(found[0] < centre[0], "зеркальный маркер слева: {found:?}");
        assert!(found[1] < centre[1], "по часовой левая сторона уходит вверх: {found:?}");
    }
    assert_no_validation_errors(&context);
}

#[test]
fn zero_angle_gives_the_same_bytes_as_no_roll_at_all() {
    let Some(context) = gpu_context_or_skip() else { return };
    {
        let source = coordinate_source(&context, 128, 72);
        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 1).unwrap();
        let content = vk::Extent2D { width: 128, height: 72 };
        let size = (64_u32, 36_u32);
        let plain = compose(
            &context,
            &mut compositor,
            &source,
            &SourceWindow::of_content(content),
            size,
        );
        let zero = SourceWindow::of_content(content).with_display_roll(DisplayRoll::new(0.0).unwrap());
        let zero_image = compose(&context, &mut compositor, &source, &zero, size);
        assert_eq!(zero_image, plain, "нулевой угол — побитово прежний результат");
        // Сравнение двух одинаково сломанных картинок ничего бы не доказало: «прежний результат» — это прямое
        // отображение (пиксель назначения показывает ту же точку источника, масштаб 2:1).
        for (x, y) in [(10_u32, 5_u32), (32, 18), (60, 30)] {
            let shown = source_point_shown_by(plain.pixel(x, y).unwrap());
            let straight = [(x as f32 + 0.5) * 2.0, (y as f32 + 0.5) * 2.0];
            assert!(
                (shown[0] - straight[0]).abs() <= 1.5 && (shown[1] - straight[1]).abs() <= 1.5,
                "({x}, {y}): показана {shown:?}, прямое отображение даёт {straight:?}"
            );
        }
        // Контроль, что сравнение чувствительно: заметный угол меняет байты.
        let tilted = SourceWindow::of_content(content).with_display_roll(DisplayRoll::new(0.2).unwrap());
        assert_ne!(compose(&context, &mut compositor, &source, &tilted, size), plain);
    }
    assert_no_validation_errors(&context);
}

#[test]
fn no_pixel_takes_the_border_colour_on_wide_tall_and_square_rectangles_up_to_thirty_degrees() {
    let Some(context) = gpu_context_or_skip() else { return };
    {
        // (имя, размер источника, размер назначения): вдвое больше назначения — как видеоцепочка на экране телефона.
        let cases = [
            ("16:9", (128_u32, 72_u32), (64_u32, 36_u32)),
            ("9:16", (72, 128), (36, 64)),
            ("квадрат", (96, 96), (48, 48)),
        ];
        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 1).unwrap();
        for (name, source_size, size) in cases {
            let source = coordinate_source(&context, source_size.0, source_size.1);
            let content = vk::Extent2D {
                width: source_size.0,
                height: source_size.1,
            };
            for degrees in [30.0_f32, -30.0, 5.0, -5.0] {
                let roll = DisplayRoll::new(degrees.to_radians()).unwrap();
                let window = SourceWindow::of_content(content).with_display_roll(roll);
                let image = compose(&context, &mut compositor, &source, &window, size);
                for y in 0..image.height {
                    for x in 0..image.width {
                        let pixel = image.pixel(x, y).unwrap();
                        assert_eq!(
                            pixel[2], INTERIOR_BLUE,
                            "{name} {degrees}°: пиксель ({x}, {y}) = {pixel:?} подмешал рамку/фон источника"
                        );
                    }
                }
                // Картинка заполняет прямоугольник целиком: ни одного фонового (чёрного) пикселя.
                assert!(
                    (0..image.height).all(|y| (0..image.width).all(|x| image.pixel(x, y).unwrap()[3] == 255)),
                    "{name} {degrees}°: прозрачные/фоновые пиксели"
                );
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn rolled_picture_keeps_the_centre_fixed_and_scales_by_the_documented_zoom() {
    let Some(context) = gpu_context_or_skip() else { return };
    {
        let source = coordinate_source(&context, 128, 72);
        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 1).unwrap();
        let content = vk::Extent2D { width: 128, height: 72 };
        let size = (64_u32, 36_u32);
        let roll = DisplayRoll::new(30.0_f32.to_radians()).unwrap();
        let window = SourceWindow::of_content(content).with_display_roll(roll);
        let image = compose(&context, &mut compositor, &source, &window, size);
        // Центр цели показывает центр источника (поворот и увеличение идут вокруг центра прямоугольника).
        let centre_pixel = image.pixel(32, 18).unwrap();
        let shown = source_point_shown_by(centre_pixel);
        assert!(
            (shown[0] - 64.0).abs() <= 1.5 && (shown[1] - 36.0).abs() <= 1.5,
            "{shown:?}"
        );
        // Увеличение: образ горизонтального смещения в 10 пикселей назначения по прямой от центра (направление
        // поворота) равен 10·2/zoom текселям источника.
        let zoom = roll.zoom_for(size.0, size.1);
        let step_pixels = 10.0_f32;
        let (sin, cos) = 30.0_f32.to_radians().sin_cos();
        // Пиксель на расстоянии 10 вдоль направления (cos, sin) смотрит в источник вдоль оси +x на 10·2/zoom текселей.
        let probe = [
            (32.0 + step_pixels * cos).round() as u32,
            (18.0 + step_pixels * sin).round() as u32,
        ];
        let shown_probe = source_point_shown_by(image.pixel(probe[0], probe[1]).unwrap());
        let along_x = shown_probe[0] - 64.0;
        assert!(
            (along_x - step_pixels * 2.0 / zoom).abs() <= 1.2,
            "смещение {along_x} текселей, ожидалось ≈ {} при zoom {zoom}",
            step_pixels * 2.0 / zoom
        );
    }
    assert_no_validation_errors(&context);
}
