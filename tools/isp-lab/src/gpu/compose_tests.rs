//! Тесты сборки картинки окна: настоящий GPU (validation FULL), источники с известным содержимым, проверка
//! байтов результата против независимой модели на CPU.
//!
//! Пропуск без GPU — только осознанно: `FASTICAMERA_SKIP_GPU_TESTS=1` (как в `crates/lab-stages/tests`).

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, WorkgroupCount};
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::kit_test_support::run_one_shot_blocking_traced;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};
use gpu_vulkan::validation::ValidationMode;

use super::*;
use crate::view::{ComparisonLayout, Side, ViewTransform, Zoom};

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
const FRAME: PixelExtent = PixelExtent { width: 64, height: 48 };
const VIEWPORT: PixelExtent = PixelExtent {
    width: 160,
    height: 120,
};
/// Последнее использование источника, который производитель отдал на чтение в compute.
const READABLE: StorageImagePreviousUse = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);

fn gpu_context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. {SKIP_ENV}=1 — пропустить осознанно"),
    }
}

fn assert_no_validation_errors(context: &GpuContext) {
    context.wait_idle().unwrap();
    let report = context.validation_report();
    assert_eq!(report.errors, 0, "validation: {report:?}");
}

/// Узор тестовой заливки (шейдер `test_fill.comp`) и его модель на CPU.
#[derive(Debug, Clone, Copy)]
enum Pattern {
    Uniform(f32),
    Coordinates,
    Stripes,
}

impl Pattern {
    fn mode_and_level(self) -> (u32, f32) {
        match self {
            Self::Uniform(level) => (0, level),
            Self::Coordinates => (1, 0.0),
            Self::Stripes => (2, 0.0),
        }
    }

    /// Точное значение отсчёта (все значения узоров точны в fp16).
    fn texel(self, x: u32, y: u32) -> [f32; 3] {
        match self {
            Self::Uniform(level) => [level; 3],
            Self::Coordinates => [x as f32 / 128.0, y as f32 / 128.0, 0.25],
            Self::Stripes => [
                if x % 2 == 1 { 0.75 } else { 0.125 },
                if y % 2 == 1 { 0.75 } else { 0.125 },
                0.25,
            ],
        }
    }
}

fn byte_of(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn bytes_of(rgb: [f32; 3]) -> [u8; 4] {
    [byte_of(rgb[0]), byte_of(rgb[1]), byte_of(rgb[2]), 255]
}

/// Пиксель картинки окна.
fn pixel(frame: &ComposedFrame, x: u32, y: u32) -> [u8; 4] {
    let start = ((y * frame.picture.extent.width + x) * 4) as usize;
    frame.picture.rgba8[start..start + 4].try_into().unwrap()
}

/// Источник: картинка fp16 нужного размера и заливающий пайплайн (живёт до конца теста).
struct Source {
    image: StorageImage,
    filler: ComputePipeline,
}

impl Source {
    fn new(context: &GpuContext, extent: PixelExtent) -> Self {
        let image = StorageImage::new(
            context,
            &StorageImageDesc {
                extent: vk::Extent2D {
                    width: extent.width,
                    height: extent.height,
                },
                format_policy: StorageFormatPolicy::HalfFloatOnly,
                usage: StorageImageUsage::ComputeWriteSampledRead,
            },
        )
        .unwrap();
        let mut filler = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-test-fill",
                spirv: blobs::TEST_FILL_COMP,
                bindings: &[BindingKind::StorageImageWrite],
                push_constant_bytes: 16,
                specialization: &[],
                frame_slots: 1,
            },
        )
        .unwrap();
        filler
            .bind(
                0,
                &[BindingWrite {
                    binding: 0,
                    resource: image.storage_binding(),
                }],
            )
            .unwrap();
        Self { image, filler }
    }

    /// Заливка в командный буфер и отдача на чтение в compute — как делает производитель (ISP) продукта.
    fn record_fill(&self, command_buffer: vk::CommandBuffer, pattern: Pattern) {
        let extent = self.image.extent();
        self.image
            .record_prepare_for_compute_write(command_buffer, StorageImagePreviousUse::NotUsedYet);
        let (mode, level) = pattern.mode_and_level();
        let push: Vec<u8> = [extent.width, extent.height, mode, level.to_bits()]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .collect();
        let groups = WorkgroupCount::covering(extent.width, extent.height, LocalSize::new(8, 8).unwrap());
        self.filler.record_dispatch(command_buffer, 0, &push, groups).unwrap();
        self.image
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
    }

    fn compose_source(&self) -> ComposeSource<'_> {
        ComposeSource::new(&self.image, FRAME, READABLE).unwrap()
    }
}

/// Заливает источники и собирает кадр в ОДНОМ командном буфере (как будет в движке).
fn run_frame(
    context: &GpuContext,
    composer: &mut Composer,
    fills: &[(&Source, Pattern)],
    request: &ComposeRequest<'_>,
) -> Result<ComposedFrame, ComposeError> {
    let mut record_result = Ok(());
    let run = run_one_shot_blocking_traced(context, |command_buffer| {
        for (source, pattern) in fills {
            source.record_fill(command_buffer, *pattern);
        }
        record_result = composer.record(command_buffer, request);
        Ok(())
    })
    .unwrap();
    record_result?;
    composer.take_frame(&run.proof, 7)
}

fn placement(viewport: PixelExtent, layout: ComparisonLayout, view: ViewTransform) -> Placement {
    Placement::new(viewport, FRAME, layout, view)
}

fn zoomed(percent: u32, center: [f64; 2]) -> ViewTransform {
    ViewTransform {
        zoom: Zoom::percent(percent),
        center,
        rotation: crate::view::Rotation::None,
    }
}

#[test]
fn shutter_splits_left_and_right_sources_exactly_at_the_boundary() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let left = Source::new(&context, FRAME);
    let right = Source::new(&context, FRAME);
    let placement = placement(
        VIEWPORT,
        ComparisonLayout::Shutter { split: 0.3 },
        ViewTransform::fit(FRAME),
    );
    let request = ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: left.compose_source(),
        right: right.compose_source(),
        probe: None,
    };
    let frame = run_frame(
        &context,
        &mut composer,
        &[(&left, Pattern::Uniform(0.25)), (&right, Pattern::Uniform(0.75))],
        &request,
    )
    .unwrap();

    let shutter_x = placement.shutter_x.unwrap();
    assert_eq!(shutter_x, 48);
    assert_eq!(frame.picture.extent, VIEWPORT);
    assert_eq!(frame.picture.generation, 7);
    assert_eq!(frame.picture.rgba8.len(), (160 * 120 * 4) as usize);
    for y in 0..VIEWPORT.height {
        for x in 0..VIEWPORT.width {
            let expected = if x < shutter_x {
                bytes_of([0.25; 3])
            } else {
                bytes_of([0.75; 3])
            };
            assert_eq!(pixel(&frame, x, y), expected, "пиксель окна ({x}, {y})");
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn zoom_800_percent_shows_each_frame_texel_as_a_flat_8x8_block() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);
    let placement = placement(
        VIEWPORT,
        ComparisonLayout::Single(Side::Left),
        zoomed(800, [32.0, 24.0]),
    );
    let request = ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: source.compose_source(),
        right: source.compose_source(),
        probe: None,
    };
    let frame = run_frame(&context, &mut composer, &[(&source, Pattern::Coordinates)], &request).unwrap();

    for y in 0..VIEWPORT.height {
        for x in 0..VIEWPORT.width {
            let hit = placement.hit(x, y).expect("при 800% окно целиком внутри кадра");
            let expected = bytes_of(Pattern::Coordinates.texel(hit.frame_pixel[0], hit.frame_pixel[1]));
            assert_eq!(pixel(&frame, x, y), expected, "пиксель окна ({x}, {y})");
        }
    }
    // Блоки 8×8 плоские, соседние блоки различаются (центр вида лежит на границе блока).
    assert_eq!(pixel(&frame, 80, 60), pixel(&frame, 87, 67));
    assert_ne!(pixel(&frame, 79, 60), pixel(&frame, 80, 60));
    assert_ne!(pixel(&frame, 80, 59), pixel(&frame, 80, 60));
    assert_no_validation_errors(&context);
}

#[test]
fn every_rotation_shows_the_texel_the_cursor_geometry_names() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);
    use crate::view::Rotation;
    for rotation in [
        Rotation::None,
        Rotation::Clockwise90,
        Rotation::Half,
        Rotation::Clockwise270,
    ] {
        let view = ViewTransform {
            rotation,
            ..zoomed(200, [30.0, 20.0])
        };
        let placement = placement(VIEWPORT, ComparisonLayout::Single(Side::Left), view);
        let request = ComposeRequest {
            placement: &placement,
            viewport: VIEWPORT,
            left: source.compose_source(),
            right: source.compose_source(),
            probe: None,
        };
        let frame = run_frame(&context, &mut composer, &[(&source, Pattern::Coordinates)], &request).unwrap();
        // Картинка и курсор согласны в каждом пикселе: шейдер поворачивает так же, как `Placement::hit`.
        for y in 0..VIEWPORT.height {
            for x in 0..VIEWPORT.width {
                let expected = match placement.hit(x, y) {
                    Some(hit) => bytes_of(Pattern::Coordinates.texel(hit.frame_pixel[0], hit.frame_pixel[1])),
                    None => [BACKGROUND_BYTE, BACKGROUND_BYTE, BACKGROUND_BYTE, 255],
                };
                assert_eq!(pixel(&frame, x, y), expected, "{rotation:?}: пиксель окна ({x}, {y})");
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn fit_view_of_a_large_frame_averages_the_covered_texels() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);
    let viewport = PixelExtent { width: 32, height: 24 };
    let placement = placement(
        viewport,
        ComparisonLayout::Single(Side::Left),
        ViewTransform::fit(FRAME),
    );
    assert_eq!(placement.panels[0].unwrap().scale, 0.5);
    let request = ComposeRequest {
        placement: &placement,
        viewport,
        left: source.compose_source(),
        right: source.compose_source(),
        probe: None,
    };
    let frame = run_frame(&context, &mut composer, &[(&source, Pattern::Stripes)], &request).unwrap();

    for y in 0..viewport.height {
        for x in 0..viewport.width {
            // Окно накрывает блок 2×2 отсчётов кадра; среднее полос не равно ни одному отсчёту.
            let mut mean = [0.0_f32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let texel = Pattern::Stripes.texel(2 * x + dx, 2 * y + dy);
                (0..3).for_each(|channel| mean[channel] += texel[channel] / 4.0);
            }
            let expected = bytes_of(mean);
            let actual = pixel(&frame, x, y);
            for channel in 0..3 {
                assert!(
                    actual[channel].abs_diff(expected[channel]) <= 1,
                    "пиксель ({x}, {y}) канал {channel}: {actual:?}, ожидалось {expected:?}"
                );
            }
            let nearest = bytes_of(Pattern::Stripes.texel(2 * x, 2 * y));
            assert!(
                actual[0].abs_diff(nearest[0]) > 50,
                "это не ближайший отсчёт: {actual:?}"
            );
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn side_by_side_shows_the_same_frame_region_from_each_source() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let left = Source::new(&context, FRAME);
    let right = Source::new(&context, FRAME);
    let placement = placement(VIEWPORT, ComparisonLayout::SideBySide, zoomed(400, [32.0, 24.0]));
    let request = ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: left.compose_source(),
        right: right.compose_source(),
        probe: None,
    };
    let frame = run_frame(
        &context,
        &mut composer,
        &[(&left, Pattern::Coordinates), (&right, Pattern::Stripes)],
        &request,
    )
    .unwrap();

    let half = VIEWPORT.width / 2;
    for y in 0..VIEWPORT.height {
        for x in 0..half {
            let left_hit = placement.hit(x, y).unwrap();
            let right_hit = placement.hit(x + half, y).unwrap();
            assert_eq!(
                left_hit.frame_pixel, right_hit.frame_pixel,
                "панели показывают разные участки"
            );
            let [frame_x, frame_y] = left_hit.frame_pixel;
            assert_eq!(
                pixel(&frame, x, y),
                bytes_of(Pattern::Coordinates.texel(frame_x, frame_y))
            );
            assert_eq!(
                pixel(&frame, x + half, y),
                bytes_of(Pattern::Stripes.texel(frame_x, frame_y))
            );
        }
    }
    assert_no_validation_errors(&context);
}

/// Окно шире кадра: по бокам поля вокруг вписанного кадра.
const WIDE_VIEWPORT: PixelExtent = PixelExtent {
    width: 200,
    height: 100,
};

#[test]
fn pixels_outside_the_frame_get_the_documented_background() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);
    let placement = placement(
        WIDE_VIEWPORT,
        ComparisonLayout::Single(Side::Left),
        ViewTransform::fit(FRAME),
    );
    let request = ComposeRequest {
        placement: &placement,
        viewport: WIDE_VIEWPORT,
        left: source.compose_source(),
        right: source.compose_source(),
        probe: None,
    };
    let frame = run_frame(&context, &mut composer, &[(&source, Pattern::Uniform(0.75))], &request).unwrap();

    let background = [BACKGROUND_BYTE, BACKGROUND_BYTE, BACKGROUND_BYTE, 255];
    for y in 0..WIDE_VIEWPORT.height {
        for x in 0..WIDE_VIEWPORT.width {
            let expected = if placement.hit(x, y).is_some() {
                bytes_of([0.75; 3])
            } else {
                background
            };
            assert_eq!(pixel(&frame, x, y), expected, "пиксель окна ({x}, {y})");
        }
    }
    assert!(
        placement.hit(2, 50).is_none() && placement.hit(100, 50).is_some(),
        "поля есть, кадр есть"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn probe_returns_exact_texels_of_both_sources_and_none_outside_the_frame() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let left = Source::new(&context, FRAME);
    let right = Source::new(&context, FRAME);
    let placement = placement(
        VIEWPORT,
        ComparisonLayout::Shutter { split: 0.5 },
        zoomed(800, [32.0, 24.0]),
    );
    let make_request = |probe| ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: left.compose_source(),
        right: right.compose_source(),
        probe,
    };
    let fills = [(&left, Pattern::Coordinates), (&right, Pattern::Uniform(0.375))];

    let hit = placement.hit(100, 50).unwrap();
    let frame = run_frame(&context, &mut composer, &fills, &make_request(Some([100, 50]))).unwrap();
    let probe = frame.probe.expect("курсор над кадром");
    assert_eq!(probe.frame_pixel, hit.frame_pixel);
    assert_eq!(
        probe.left_rgb,
        Pattern::Coordinates.texel(hit.frame_pixel[0], hit.frame_pixel[1])
    );
    assert_eq!(probe.right_rgb, [0.375; 3]);

    // Без курсора пробника нет, картинка та же.
    let no_probe = run_frame(&context, &mut composer, &fills, &make_request(None)).unwrap();
    assert_eq!(no_probe.probe, None);
    assert_eq!(no_probe.picture.rgba8, frame.picture.rgba8);

    // Курсор за пределами окна — тоже `None`.
    let outside = run_frame(&context, &mut composer, &fills, &make_request(Some([500, 5]))).unwrap();
    assert_eq!(outside.probe, None);

    // Курсор на поле вокруг вписанного кадра — `None`.
    let wide_placement = Placement::new(
        WIDE_VIEWPORT,
        FRAME,
        ComparisonLayout::Single(Side::Left),
        ViewTransform::fit(FRAME),
    );
    let wide_request = ComposeRequest {
        placement: &wide_placement,
        viewport: WIDE_VIEWPORT,
        left: left.compose_source(),
        right: right.compose_source(),
        probe: Some([2, 50]),
    };
    let on_margin = run_frame(&context, &mut composer, &fills, &wide_request).unwrap();
    assert_eq!(on_margin.probe, None);
    assert_no_validation_errors(&context);
}

#[test]
fn output_buffer_grows_with_the_viewport_and_stays_correct() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);
    for viewport in [
        PixelExtent { width: 8, height: 6 },
        PixelExtent {
            width: 320,
            height: 240,
        },
        VIEWPORT,
    ] {
        let placement = placement(
            viewport,
            ComparisonLayout::Single(Side::Left),
            ViewTransform::fit(FRAME),
        );
        let request = ComposeRequest {
            placement: &placement,
            viewport,
            left: source.compose_source(),
            right: source.compose_source(),
            probe: None,
        };
        let frame = run_frame(&context, &mut composer, &[(&source, Pattern::Uniform(0.25))], &request).unwrap();
        assert_eq!(frame.picture.extent, viewport);
        assert_eq!(
            frame.picture.rgba8.len(),
            (viewport.width * viewport.height * 4) as usize
        );
        assert!(
            frame
                .picture
                .rgba8
                .chunks_exact(4)
                .all(|texel| texel == bytes_of([0.25; 3]))
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn lifecycle_errors_are_typed_and_do_not_corrupt_state() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);
    let placement = placement(
        VIEWPORT,
        ComparisonLayout::Single(Side::Left),
        ViewTransform::fit(FRAME),
    );
    let request = ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: source.compose_source(),
        right: source.compose_source(),
        probe: None,
    };

    // Нечего забирать без record.
    let idle = run_one_shot_blocking_traced(&context, |_| Ok(())).unwrap();
    assert!(matches!(
        composer.take_frame(&idle.proof, 1),
        Err(ComposeError::NothingRecorded)
    ));

    // Второй record до take_frame — FrameInFlight; после abandon сборщик снова свободен.
    let mut second = None;
    let run = run_one_shot_blocking_traced(&context, |command_buffer| {
        source.record_fill(command_buffer, Pattern::Uniform(0.5));
        composer.record(command_buffer, &request).unwrap();
        second = Some(composer.record(command_buffer, &request));
        Ok(())
    })
    .unwrap();
    assert!(matches!(second, Some(Err(ComposeError::FrameInFlight))));
    assert!(composer.has_pending_frame());
    let frame = composer.take_frame(&run.proof, 3).unwrap();
    assert_eq!(pixel(&frame, 10, 10), bytes_of([0.5; 3]));
    assert!(!composer.has_pending_frame());

    composer.abandon_unsubmitted().unwrap();
    assert_no_validation_errors(&context);
}

#[test]
fn invalid_requests_are_rejected_before_any_command_is_recorded() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    let source = Source::new(&context, FRAME);

    // Источник не отдан на чтение в compute.
    for last_use in [
        StorageImagePreviousUse::NotUsedYet,
        StorageImagePreviousUse::ComputeWrite,
    ] {
        assert!(matches!(
            ComposeSource::new(&source.image, FRAME, last_use),
            Err(ComposeError::InvalidRequest { .. })
        ));
    }
    // Содержимое больше картинки.
    let too_big = PixelExtent { width: 65, height: 48 };
    assert!(matches!(
        ComposeSource::new(&source.image, too_big, READABLE),
        Err(ComposeError::InvalidRequest { .. })
    ));
    // Содержимое меньше картинки допустимо (запас под увеличение), но должно совпасть с кадром раскладки.
    let half_content = PixelExtent { width: 32, height: 24 };
    let partial = ComposeSource::new(&source.image, half_content, READABLE).unwrap();
    let placement = placement(
        VIEWPORT,
        ComparisonLayout::Single(Side::Left),
        ViewTransform::fit(FRAME),
    );
    let request = ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: partial,
        right: source.compose_source(),
        probe: None,
    };
    let result = run_frame(&context, &mut composer, &[(&source, Pattern::Uniform(0.5))], &request);
    assert!(matches!(result, Err(ComposeError::InvalidRequest { .. })));
    assert!(!composer.has_pending_frame(), "отказ не оставляет кадр в полёте");
    // Окно не по размеру раскладки.
    let wrong_viewport = ComposeRequest {
        placement: &placement,
        viewport: PixelExtent {
            width: 100,
            height: 100,
        },
        left: source.compose_source(),
        right: source.compose_source(),
        probe: None,
    };
    let result = run_frame(
        &context,
        &mut composer,
        &[(&source, Pattern::Uniform(0.5))],
        &wrong_viewport,
    );
    assert!(matches!(result, Err(ComposeError::InvalidRequest { .. })));
    assert_no_validation_errors(&context);
}

#[test]
fn content_smaller_than_the_image_samples_only_inside_the_content() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut composer = Composer::new(&context).unwrap();
    // Картинка-запас 64×48, содержимое — левый верхний угол 32×24 (как у ViewfinderImage с запасом под увеличение).
    let source = Source::new(&context, FRAME);
    let content = PixelExtent { width: 32, height: 24 };
    let placement = Placement::new(
        VIEWPORT,
        content,
        ComparisonLayout::Single(Side::Left),
        ViewTransform::fit(content),
    );
    let partial = ComposeSource::new(&source.image, content, READABLE).unwrap();
    let request = ComposeRequest {
        placement: &placement,
        viewport: VIEWPORT,
        left: partial,
        right: partial,
        probe: Some([159, 119]),
    };
    let frame = run_frame(&context, &mut composer, &[(&source, Pattern::Coordinates)], &request).unwrap();
    // Последний пиксель окна — последний отсчёт содержимого (31, 23), а не отсчёт запаса.
    assert_eq!(frame.probe.unwrap().frame_pixel, [31, 23]);
    assert_eq!(pixel(&frame, 159, 119), bytes_of(Pattern::Coordinates.texel(31, 23)));
    assert_no_validation_errors(&context);
}

/// Раскладка push-констант Rust совпадает с блоками GLSL по именам и порядку полей.
#[test]
fn push_constant_layout_matches_the_glsl_blocks() {
    let source = include_str!("../../shaders/compose.comp");
    let members = |opening: &str| -> Vec<String> {
        let body = source.split(opening).nth(1).expect("блок есть в шейдере");
        body.split('}')
            .next()
            .unwrap()
            .lines()
            .filter_map(|line| {
                let declaration = line
                    .split("//")
                    .next()
                    .unwrap()
                    .trim()
                    .strip_suffix(';')?
                    .trim()
                    .to_owned();
                let name = declaration.split_whitespace().last()?;
                Some(name.split('[').next().unwrap().to_owned())
            })
            .collect()
    };
    let mut expected_header: Vec<String> = HEADER_FIELDS.iter().map(|name| (*name).to_owned()).collect();
    expected_header.push("panels".to_owned());
    assert_eq!(members("uniform ComposeParameters {"), expected_header);
    assert_eq!(
        members("struct PanelParameters {"),
        PANEL_FIELDS.map(str::to_owned).to_vec()
    );
    assert!(source.contains(&format!("panels[{PANEL_COUNT}]")));
    assert_eq!(PUSH_CONSTANT_BYTES, 80);
}
