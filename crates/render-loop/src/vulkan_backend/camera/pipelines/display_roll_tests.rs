//! GPU-тесты контр-вращения показа видеоцепочки («окно в мир») на ЧИТАЕМОЙ offscreen-цели: настоящие `CameraPipelines`,
//! настоящая видеоцепочка `VideoFastIsp`, настоящий компоновщик. Swapchain headless-стенда прочитать нельзя, поэтому
//! пиксели экрана проверяются здесь (как места видоискателя в `screen_tests.rs`).
//!
//! Сюжет — две половины сенсора: левая яркая, правая тёмная. Сенсор снят в ориентации `Degrees90`, поэтому на
//! портретном экране граница между половинами лежит ГОРИЗОНТАЛЬНО посередине. Наклон этой линии на экране и есть
//! наблюдаемый результат поворота. Ожидание выводится из геометрии: картина, повёрнутая на экранный угол `θ` по
//! часовой (ось `y` вниз), смещает точку на горизонтали справа от центра на `dx·tg θ` вниз.

use ash::vk;
use camera_contract::geometry::SensorOrientation;
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::compositor::LogicalRect;
use gpu_vulkan::offscreen::Rgba8Image;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::sampled_texture::{SampledTexture, TextureDesc, TextureFormat};
use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{IspStageSet, ViewfinderGeometry};

use super::scope_frame_tests::{isp_params_of, stream_passport};
use super::screen_tests::{Stand, context_or_skip, pixel, rect};
use super::video_chain::{VideoChainSpec, VideoChainWarpMode};
use super::{NewIspFrame, ScreenContent, ShowFrameAs, StagedDisplayPip};
use crate::config::{ScopesConfig, ViewfinderDenoiseMode};
use crate::viewfinder::{HorizonLeveling, VideoHorizonFacts, VideoProbeColorMode, ViewfinderMosaicPath};
use gpu_vulkan::backdrop::SubmissionSerial;

/// Уровни сюжета (в единицах RAW с чёрным 64): тёмная половина заметно светлее чёрного, чтобы углы не путались с фоном.
const BRIGHT_LEVEL: u16 = 900;
const DARK_LEVEL: u16 = 300;
const RAW_WIDTH: u32 = 256;
const RAW_HEIGHT: u32 = 192;

/// Факты горизонта кадра с заданным контр-вращением (остальное — «ровный горизонт»).
fn facts(counter_rotation_rad: f64) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad,
        file_tilt_rad: Some(0.0),
        leveling: HorizonLeveling::Level,
        missing_reference: false,
    }
}

/// Сюжет: левая половина сенсора яркая, правая тёмная.
fn split_texels() -> Vec<u16> {
    (0..RAW_HEIGHT)
        .flat_map(|_| (0..RAW_WIDTH).map(|x| if x < RAW_WIDTH / 2 { BRIGHT_LEVEL } else { DARK_LEVEL }))
        .collect()
}

/// Стенд: конвейеры показа с активной видеоцепочкой и сюжетом.
struct RollStand {
    stand: Stand,
    raw: SyntheticRaw16,
    serial: u64,
}

impl RollStand {
    fn start(context: &gpu_vulkan::context::GpuContext) -> Self {
        let mut stand = Stand::with_scopes(context, &ScopesConfig::default());
        stand
            .pipelines
            .activate_video_chain(
                1,
                VideoChainSpec {
                    target_extent: vk::Extent2D { width: 128, height: 72 },
                    fps: 60,
                    stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
                    field_request: video_stabilization::ProcessingFieldRequest::UNSTABILIZED,
                    warp_mode: VideoChainWarpMode::Disabled,
                    zoom_planning: crate::video_zoom_plan::ZoomPlanning::WideOnly,
                },
                VideoProbeColorMode::Sdr8,
                crate::config::EncoderWritePolicy::Copy,
                isp_vulkan::video::VideoPreviewScale::Full,
            )
            .expect("видеоцепочка активна");
        let raw = SyntheticRaw16::new(context, RAW_WIDTH, RAW_HEIGHT, &split_texels()).expect("синтетический RAW");
        Self { stand, raw, serial: 0 }
    }

    /// Один кадр камеры: проход видеоцепочки и компоновка на экран. Возвращает картинку цели и прямоугольник кадра.
    fn show_frame(&mut self, horizon: Option<VideoHorizonFacts>, mirror: HorizonMirror) -> (Rgba8Image, LogicalRect) {
        self.serial += 1;
        let serial = self.serial;
        let passport = stream_passport();
        let params = isp_params_of(&passport);
        let geometry = ViewfinderGeometry::from_crop(
            passport.valid_area,
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees90,
        )
        .expect("геометрия");
        let mut destination = None;
        let raw = &self.raw;
        let image = self.stand.frame(|pipelines, target| {
            let recording = pipelines.record_new_frame(
                target,
                &NewIspFrame {
                    submission: SubmissionSerial(serial),
                    source: &raw.source(),
                    params: &params,
                    geometry,
                    stages: IspStageSet::ALL,
                    mosaic_path: ViewfinderMosaicPath::CleanedMosaic,
                    denoise_mode: ViewfinderDenoiseMode::Off,
                    preview_plan: None,
                    stream: StreamGeneration(1),
                    frame_number: serial,
                    show: ShowFrameAs::Live,
                    mirror: mirror.into(),
                    warp_grid: None,
                    horizon,
                },
                None,
                None,
                rect(0.0, 0.0, 1.0, 1.0),
            );
            recording
                .isp
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: error.to_string(),
                })?;
            destination = match recording.screen {
                ScreenContent::Viewfinder { destination } => Some(destination),
                other => {
                    return Err(gpu_vulkan::error::GpuError::InvalidState {
                        what: format!("на экране не видоискатель: {other:?}"),
                    });
                }
            };
            Ok(())
        });
        (image, destination.expect("прямоугольник кадра"))
    }
}

/// Зеркало показа в тестах (`On`/`Off`) с понятными именами на месте вызова.
#[derive(Clone, Copy)]
enum HorizonMirror {
    Straight,
    Mirrored,
}

impl From<HorizonMirror> for HorizontalMirror {
    fn from(value: HorizonMirror) -> Self {
        match value {
            HorizonMirror::Straight => HorizontalMirror::Off,
            HorizonMirror::Mirrored => HorizontalMirror::On,
        }
    }
}

fn luma(image: &Rgba8Image, x: u32, y: u32) -> f32 {
    let [r, g, b, _] = pixel(image, x, y);
    0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)
}

/// Строка (дробная) границы «яркое сверху → тёмное снизу» в колонке `x` внутри прямоугольника кадра.
fn boundary_row(image: &Rgba8Image, destination: LogicalRect, x: u32) -> f32 {
    let top = destination.y + 2;
    let bottom = destination.y + destination.height - 2;
    let bright = luma(image, x, top);
    let dark = luma(image, x, bottom);
    assert!(
        bright > dark + 40.0,
        "колонка {x}: сверху {bright}, снизу {dark} — половины различимы"
    );
    let middle = 0.5 * (bright + dark);
    for y in top..bottom {
        let upper = luma(image, x, y);
        let lower = luma(image, x, y + 1);
        if upper >= middle && lower < middle {
            // Линейная подстройка до долей пикселя.
            return y as f32 + (upper - middle) / (upper - lower).max(1e-3);
        }
    }
    panic!("в колонке {x} граница половин не найдена");
}

/// Наклон границы между колонками `left` и `right`: смещение по `y` на пиксель по `x` (положительное — вниз вправо).
fn boundary_slope(image: &Rgba8Image, destination: LogicalRect, left: u32, right: u32) -> f32 {
    (boundary_row(image, destination, right) - boundary_row(image, destination, left)) / (right - left) as f32
}

fn probe_columns(destination: LogicalRect) -> (u32, u32) {
    let x0 = destination.x;
    (x0 + destination.width / 4, x0 + destination.width * 3 / 4)
}

/// Ни один из четырёх углов прямоугольника кадра не чёрный: поворот не открыл пустоту.
fn assert_corners_covered(image: &Rgba8Image, destination: LogicalRect, label: &str) {
    let x0 = destination.x;
    let y0 = destination.y;
    for (name, x, y) in [
        ("левый верх", x0 + 1, y0 + 1),
        ("правый верх", x0 + destination.width - 2, y0 + 1),
        ("левый низ", x0 + 1, y0 + destination.height - 2),
        ("правый низ", x0 + destination.width - 2, y0 + destination.height - 2),
    ] {
        assert!(
            luma(image, x, y) > 20.0,
            "{label}: {name} ({x},{y}) пустой: {:?}",
            pixel(image, x, y)
        );
    }
}

/// Отрицательное контр-вращение (камера завалена по часовой, ролик ровный) поворачивает показ ПРОТИВ часовой: правая
/// сторона горизонтальной границы поднимается. Угол и увеличение, ушедшие в компоновщик, видны в диагностике.
#[test]
fn counter_rotation_turns_the_shown_picture_against_the_clock_and_keeps_the_corners_covered() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let (straight, destination) = stand.show_frame(None, HorizonMirror::Straight);
    let (left, right) = probe_columns(destination);
    assert!(
        boundary_slope(&straight, destination, left, right).abs() < 0.01,
        "без горизонта граница горизонтальна"
    );
    assert_eq!(stand.stand.pipelines.display_roll_stats().last_applied(), None);

    let counter = (-10.0_f64).to_radians();
    let (rolled, rolled_destination) = stand.show_frame(Some(facts(counter)), HorizonMirror::Straight);
    assert_eq!(
        rolled_destination, destination,
        "поворот не меняет место кадра на экране"
    );
    let slope = boundary_slope(&rolled, destination, left, right);
    let expected = counter.tan() as f32; // отрицательный: вправо границы идёт вверх
    assert!(
        slope < -0.1,
        "правая сторона поднялась (против часовой): наклон {slope}"
    );
    assert!(
        (slope - expected).abs() < 0.03,
        "наклон {slope}, ждали ≈ {expected} (tg 10°)"
    );
    assert_corners_covered(&rolled, destination, "против часовой 10°");

    let applied = stand
        .stand
        .pipelines
        .display_roll_stats()
        .last_applied()
        .expect("поворот отдан компоновщику");
    assert!(
        (f64::from(applied.screen_clockwise_rad) - counter).abs() < 1e-6,
        "{applied:?}"
    );
    let expected_zoom = gpu_vulkan::display_roll::DisplayRoll::new(applied.screen_clockwise_rad)
        .expect("угол принят")
        .zoom_for(destination.width, destination.height);
    assert_eq!(applied.zoom, expected_zoom);
    assert!(applied.zoom > 1.0);
    // Факты горизонта доступны диагностике вместе с кадром.
    assert_eq!(
        stand.stand.pipelines.video_chain_telemetry().horizon,
        Some(facts(counter))
    );
}

/// Положительное контр-вращение — по часовой: правая сторона границы опускается. Знак не зависит от того, какой из
/// двух поворотов проверен первым (оба направления проверены на живой цепочке).
#[test]
fn positive_counter_rotation_turns_the_picture_clockwise() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let (_, destination) = stand.show_frame(None, HorizonMirror::Straight);
    let (left, right) = probe_columns(destination);
    let counter = 6.0_f64.to_radians();
    let (rolled, _) = stand.show_frame(Some(facts(counter)), HorizonMirror::Straight);
    let slope = boundary_slope(&rolled, destination, left, right);
    assert!(slope > 0.05, "по часовой: правая сторона опустилась, наклон {slope}");
    assert!((slope - counter.tan() as f32).abs() < 0.03, "наклон {slope}");
    assert_corners_covered(&rolled, destination, "по часовой 6°");
}

/// Зеркальный показ при том же контр-вращении крутит экран в обратную сторону: зеркало меняет смысл «по часовой».
#[test]
fn mirrored_display_turns_the_picture_the_other_way_for_the_same_counter_rotation() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let (_, destination) = stand.show_frame(None, HorizonMirror::Straight);
    let (left, right) = probe_columns(destination);
    let counter = (-10.0_f64).to_radians();
    let (plain, _) = stand.show_frame(Some(facts(counter)), HorizonMirror::Straight);
    let (mirrored, _) = stand.show_frame(Some(facts(counter)), HorizonMirror::Mirrored);
    let plain_slope = boundary_slope(&plain, destination, left, right);
    let mirrored_slope = boundary_slope(&mirrored, destination, left, right);
    assert!(plain_slope < -0.1, "без зеркала против часовой: {plain_slope}");
    assert!(mirrored_slope > 0.1, "с зеркалом по часовой: {mirrored_slope}");
    assert!(
        (plain_slope + mirrored_slope).abs() < 0.03,
        "углы равны по величине: {plain_slope} и {mirrored_slope}"
    );
    let applied = stand
        .stand
        .pipelines
        .display_roll_stats()
        .last_applied()
        .expect("поворот");
    assert!(
        applied.screen_clockwise_rad > 0.0,
        "экранный угол по часовой: {applied:?}"
    );
    assert_corners_covered(&mirrored, destination, "зеркало");
}

/// Нулевое контр-вращение (факты есть, угла нет) показывает ровно то же самое, что кадр без горизонта: ни одного
/// отличающегося байта и никакого учтённого поворота.
#[test]
fn zero_counter_rotation_shows_the_same_bytes_as_no_horizon_at_all() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let (without, destination) = stand.show_frame(None, HorizonMirror::Straight);
    let (with_zero, _) = stand.show_frame(Some(facts(0.0)), HorizonMirror::Straight);
    assert_eq!(
        with_zero.pixels, without.pixels,
        "нулевой угол = показ как прежде, байт в байт"
    );
    assert_eq!(stand.stand.pipelines.display_roll_stats().last_applied(), None);
    assert_eq!(stand.stand.pipelines.video_chain_telemetry().horizon, Some(facts(0.0)));
    assert_eq!(stand.stand.pipelines.video_chain_telemetry().display_rolls_rejected, 0);
    let (left, right) = probe_columns(destination);
    assert!(boundary_slope(&with_zero, destination, left, right).abs() < 0.01);
}

/// Угол, который компоновщик принять не может, не роняет кадр и не прячется: показ идёт без поворота, отказ посчитан.
#[test]
fn an_angle_the_compositor_cannot_take_is_shown_straight_and_counted() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let (straight, destination) = stand.show_frame(None, HorizonMirror::Straight);
    let (not_a_number, _) = stand.show_frame(Some(facts(f64::NAN)), HorizonMirror::Straight);
    assert_eq!(not_a_number.pixels, straight.pixels);
    let telemetry = stand.stand.pipelines.video_chain_telemetry();
    assert_eq!(telemetry.display_rolls_rejected, 1);
    assert_eq!(stand.stand.pipelines.display_roll_stats().last_applied(), None);
    let (left, right) = probe_columns(destination);
    assert!(boundary_slope(&not_a_number, destination, left, right).abs() < 0.01);
}

/// Кадр, чей сабмит не ушёл в очередь, не оставляет свой угол на экране: показ возвращается к последнему
/// ПОДТВЕРЖДЁННОМУ кадру (не к нулю и не к неподтверждённому).
#[test]
fn an_unsubmitted_frame_does_not_leave_its_angle_on_screen() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let (_, destination) = stand.show_frame(None, HorizonMirror::Straight);
    let (left, right) = probe_columns(destination);
    let confirmed = (-8.0_f64).to_radians();
    stand.show_frame(Some(facts(confirmed)), HorizonMirror::Straight); // подтверждён сборкой слота в `Stand::frame`

    // Следующий кадр записан с другим углом, но в очередь не ушёл.
    stand.serial += 1;
    let serial = stand.serial;
    let passport = stream_passport();
    let params = isp_params_of(&passport);
    let geometry = ViewfinderGeometry::from_crop(
        passport.valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
    )
    .expect("геометрия");
    let raw = &stand.raw;
    let pipelines = &mut stand.stand.pipelines;
    stand
        .stand
        .target
        .render(|command_buffer, pattern_target| {
            let target = super::FrameTarget {
                command_buffer,
                pattern_target,
                format: gpu_vulkan::offscreen::OffscreenTarget::FORMAT,
                display_color_space: gpu_vulkan::swapchain::DisplayColorSpace::Srgb,
                transform: gpu_vulkan::test_pattern::SurfaceTransform::Identity,
                ring_slot: 0,
            };
            let recording = pipelines.record_new_frame(
                &target,
                &NewIspFrame {
                    submission: SubmissionSerial(serial),
                    source: &raw.source(),
                    params: &params,
                    geometry,
                    stages: IspStageSet::ALL,
                    mosaic_path: ViewfinderMosaicPath::CleanedMosaic,
                    denoise_mode: ViewfinderDenoiseMode::Off,
                    preview_plan: None,
                    stream: StreamGeneration(1),
                    frame_number: serial,
                    show: ShowFrameAs::Live,
                    mirror: HorizontalMirror::Off,
                    warp_grid: None,
                    horizon: Some(facts(0.3)),
                },
                None,
                None,
                rect(0.0, 0.0, 1.0, 1.0),
            );
            recording
                .isp
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: error.to_string(),
                })
        })
        .expect("кадр записан");
    pipelines.note_frame_not_submitted(0).expect("слот сброшен");
    let mut stats = crate::vulkan_backend::camera::viewfinder_stats::DenoiseStats::test_dummy(4);
    let _ = pipelines.collect_slot(0, &mut stats);

    // Перекомпоновка без нового кадра: показывается подтверждённый кадр с его углом.
    let image = stand.stand.frame(|pipelines, target| {
        let recording = pipelines.record_recompose_as(target, None, rect(0.0, 0.0, 1.0, 1.0), ShowFrameAs::Live);
        assert!(
            matches!(recording.screen, ScreenContent::Viewfinder { .. }),
            "{:?}",
            recording.screen
        );
        Ok(())
    });
    let slope = boundary_slope(&image, destination, left, right);
    assert!(
        (slope - confirmed.tan() as f32).abs() < 0.03,
        "угол подтверждённого кадра ({} рад): наклон {slope}",
        confirmed
    );
    let applied = stand
        .stand
        .pipelines
        .display_roll_stats()
        .last_applied()
        .expect("поворот");
    assert!(
        (f64::from(applied.screen_clockwise_rad) - confirmed).abs() < 1e-6,
        "{applied:?}"
    );
}

/// `Dual-Cam`: двухслойная композиция поворот не поддерживает. Кадр НЕ превращается в чёрный и НЕ падает: основной слой
/// показан без поворота (байты те же, что у кадра без горизонта с тем же вторым слоем), пропуск посчитан, «применённого»
/// поворота нет.
#[test]
fn dual_cam_display_drops_the_roll_instead_of_failing_and_counts_the_skip() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    let texels: Vec<u8> = (0..16 * 16).flat_map(|_| [200_u8, 40, 40, 255]).collect();
    let secondary = SampledTexture::upload(
        &context,
        &TextureDesc {
            extent: vk::Extent2D { width: 16, height: 16 },
            format: TextureFormat::Rgba8Unorm,
            label: "второй слой",
        },
        &texels,
    )
    .expect("текстура");
    let stage_secondary = |stand: &mut RollStand| {
        stand.stand.pipelines.stage_display_pip(Some(StagedDisplayPip {
            secondary_image: secondary.sampled_view(),
            secondary_window: SourceWindow::full(secondary.sampled_view().extent),
            pip: video_contract::PipGeometry::default(),
            primary_blur_px: 0.0,
        }));
    };
    stage_secondary(&mut stand);
    let (without_horizon, _) = stand.show_frame(None, HorizonMirror::Straight);
    assert_eq!(
        stand.stand.pipelines.display_roll_stats().skipped_dual_cam(),
        0,
        "поворота не было — пропуска нет"
    );

    stage_secondary(&mut stand);
    let counter = (-10.0_f64).to_radians();
    let (with_horizon, _) = stand.show_frame(Some(facts(counter)), HorizonMirror::Straight);
    assert_eq!(stand.stand.pipelines.display_roll_stats().skipped_dual_cam(), 1);
    assert_eq!(stand.stand.pipelines.display_roll_stats().last_applied(), None);
    assert_eq!(
        with_horizon.pixels, without_horizon.pixels,
        "двухслойный показ с горизонтом = показ без горизонта"
    );
}

/// Кодер и файл поворота не видят: окно, с которым цепочка отдаёт кадр кодеру, ровно то же, что без горизонта; поворот
/// лежит только в окне показа. (Окно описывает всю выборку из одной и той же картинки цепочки, поэтому равенство окон
/// означает и равенство байт кодера.)
#[test]
fn the_encoder_window_never_carries_the_display_roll() {
    let Some(context) = context_or_skip() else { return };
    let mut stand = RollStand::start(&context);
    stand.show_frame(None, HorizonMirror::Straight);
    let (_, plain_encoder_window) = stand
        .stand
        .pipelines
        .video_chain
        .live_full_frame_source(super::video_chain::pictures::FullPictureAge::LatestOnly)
        .expect("источник кодера");
    let (_, plain_display_window) = stand
        .stand
        .pipelines
        .video_chain
        .live_display_source()
        .expect("источник показа");
    assert_eq!(plain_display_window.display_roll(), None);

    stand.show_frame(Some(facts((-10.0_f64).to_radians())), HorizonMirror::Straight);
    let (_, encoder_window) = stand
        .stand
        .pipelines
        .video_chain
        .live_full_frame_source(super::video_chain::pictures::FullPictureAge::LatestOnly)
        .expect("источник кодера");
    let (_, display_window) = stand
        .stand
        .pipelines
        .video_chain
        .live_display_source()
        .expect("источник показа");
    assert_eq!(
        encoder_window, plain_encoder_window,
        "окно кодера не зависит от горизонта"
    );
    assert_eq!(encoder_window.display_roll(), None);
    let roll = display_window.display_roll().expect("показ повёрнут");
    assert!(roll.clockwise_rad() < 0.0);
    assert_eq!(
        display_window.without_display_roll(),
        plain_display_window,
        "кроме поворота окно показа то же"
    );
}
