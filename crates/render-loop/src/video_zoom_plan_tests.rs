//! Два плана по зуму: таблица «файл × режим × зум → шаг и поле», автомат переключения, геометрия зума наружу.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use video_contract::{HorizonBehavior, StabilizationMode};
use video_stabilization::{FramingPolicy, HorizonLevelingCropPolicy, ProcessingFieldRequest};

use super::*;

const MAIN: PixelSize = PixelSize::new(4096, 3072);
/// Оптическая ось основной камеры выше центра на 21 px.
const MAIN_AXIS: (f64, f64) = (2048.0, 1536.0 - 21.0);
const FRAME_NS: u64 = 16_666_667;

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

fn valid_of(size: PixelSize) -> PixelRect {
    PixelRect { left: 0, top: 0, size }
}

fn view(zoom: f64) -> ZoomView {
    ZoomView {
        zoom,
        window_center: MAIN_AXIS,
    }
}

/// Окно зума в пикселях сенсора для вида `view`: окно режима `1.0×`, поделённое на зум, вокруг центра вида.
fn window_rect(area: VideoProcessingArea, view: ZoomView) -> PixelRect {
    let chain = PixelSize::new(area.chain_extent.width, area.chain_extent.height);
    let unit = area.request.resolve(MAIN, chain).expect("поле").window_width_px();
    let width = f64::from(unit) / view.zoom;
    let height = width * f64::from(chain.height) / f64::from(chain.width);
    PixelRect {
        left: (view.window_center.0 - width / 2.0).round() as u32,
        top: (view.window_center.1 - height / 2.0).round() as u32,
        size: PixelSize::new(width.round() as u32, height.round() as u32),
    }
}

fn contains(outer: PixelRect, inner: PixelRect) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.left + inner.size.width <= outer.left + outer.size.width
        && inner.top + inner.size.height <= outer.top + outer.size.height
}

fn cells(plan: &PreviewGridPlan) -> u64 {
    u64::from(plan.output_cells.width) * u64::from(plan.output_cells.height)
}

/// Таблица для отчёта и проверки: чёткий план не дороже широкого по ячейкам, ёмкость та же, окно в обработанных
/// пикселях не мельче `0.6×` файла (раньше при `2×` в `1080p` — `0.5×`; у режимов со стабилизацией запас хода окна
/// в пикселях сенсора прежний, поэтому при тех же ячейках шаг чуть крупнее `1.0`: цена названа в отчёте), в `4K` чёткого плана нет.
#[test]
fn sharp_scale_table_by_file_mode_and_zoom() {
    let modes = [
        ("Off", StabilizationMode::Off, HorizonBehavior::Disabled),
        ("Standard", StabilizationMode::Standard, HorizonBehavior::Disabled),
        ("Action", StabilizationMode::Action, HorizonBehavior::Disabled),
    ];
    let files = [("1080p", (1920, 1080), 2.13), ("720p", (1280, 720), 3.2)];
    for (file_name, file, max_zoom) in files {
        for (mode_name, mode, horizon) in modes {
            let area = area(mode, horizon, file);
            let wide = area.plan(valid_of(MAIN), SensorOrientation::Degrees90).unwrap();
            let wide_step = wide.sensor_px_per_preview_cell.0 / 2.0;
            let unit_window = f64::from(
                area.request
                    .resolve(MAIN, PixelSize::new(file.0, file.1))
                    .unwrap()
                    .window_width_px(),
            );
            for zoom in [1.5_f64, 2.0, 2.13, 3.0, 4.0] {
                let sharp = area
                    .sharp_plan(valid_of(MAIN), SensorOrientation::Degrees90, view(zoom))
                    .unwrap();
                let Some(sharp) = sharp else {
                    println!("{file_name} {mode_name} z={zoom}: чёткого плана нет (широкий шаг {wide_step:.2})");
                    continue;
                };
                let step = sharp.sensor_px_per_preview_cell.0 / 2.0;
                let window_px = unit_window / zoom;
                let sharp_window_in_file = window_px / step / f64::from(file.0);
                let wide_window_in_file = window_px / wide_step / f64::from(file.0);
                println!(
                    "{file_name} {mode_name} z={zoom}: шаг {step:.3} (широкий {wide_step:.3}), окно/файл {sharp_window_in_file:.2} \
                     (раньше {wide_window_in_file:.2}), ячеек {}x{} (широкий {}x{})",
                    sharp.output_cells.width,
                    sharp.output_cells.height,
                    wide.output_cells.width,
                    wide.output_cells.height
                );
                assert!(
                    cells(&sharp) <= cells(&wide),
                    "{file_name} {mode_name} z={zoom}: чёткий план дороже"
                );
                assert!(
                    sharp.output_cells.width <= wide.capacity_cells.width
                        && sharp.output_cells.height <= wide.capacity_cells.height
                );
                assert_eq!(
                    sharp.capacity_cells, wide.capacity_cells,
                    "ёмкость должна остаться широкой"
                );
                assert!(step >= 1.0 && step <= wide_step + 1e-6);
                if zoom <= max_zoom {
                    assert!(
                        sharp_window_in_file >= 0.6,
                        "{file_name} {mode_name} z={zoom}: окно {sharp_window_in_file:.2} файла — растянуто"
                    );
                    assert!(
                        sharp_window_in_file > wide_window_in_file + 0.1,
                        "{file_name} {mode_name} z={zoom}: резче широкого не стало"
                    );
                }
            }
        }
    }
    // 4K: широкий план уже читается 1:1, чёткий не нужен ни на каком зуме.
    for (mode, horizon) in [
        (StabilizationMode::Off, HorizonBehavior::Disabled),
        (StabilizationMode::Standard, HorizonBehavior::Disabled),
        (StabilizationMode::Action, HorizonBehavior::Disabled),
        (StabilizationMode::Horizon, HorizonBehavior::Leveling),
    ] {
        for zoom in [1.5_f64, 2.0, 4.0] {
            let none = area(mode, horizon, (3840, 2160))
                .sharp_plan(valid_of(MAIN), SensorOrientation::Degrees90, view(zoom))
                .unwrap();
            assert!(none.is_none(), "4K {mode:?} z={zoom}: чёткого плана быть не должно");
        }
    }
}

/// Чёткое поле следует за центром окна зума (оптическая ось не по центру, ширик — на сотни пикселей) и всегда лежит
/// внутри полезной области, а окно зума целиком внутри поля.
#[test]
fn sharp_field_follows_the_window_center_and_contains_the_window() {
    let area = area(StabilizationMode::Standard, HorizonBehavior::Disabled, (1920, 1080));
    for center in [
        MAIN_AXIS,
        (1807.0, 1515.0),
        (1300.0, 900.0),
        (2900.0, 2200.0),
        (2048.0, 1536.0),
    ] {
        let view = ZoomView {
            zoom: 2.0,
            window_center: center,
        };
        let plan = area
            .sharp_plan(valid_of(MAIN), SensorOrientation::Degrees90, view)
            .unwrap()
            .expect("чёткий план");
        assert!(
            plan.fits_within_crop(valid_of(MAIN)),
            "{center:?}: поле вышло из области"
        );
        assert!(
            contains(plan.source_crop, window_rect(area, view)),
            "{center:?}: окно {:?} не лежит в поле {:?}",
            window_rect(area, view),
            plan.source_crop
        );
    }
}

fn selector(file: (u32, u32)) -> ZoomPlanSelector {
    ZoomPlanSelector::new(
        area(StabilizationMode::Standard, HorizonBehavior::Disabled, file),
        ZoomPlanConfig::PRODUCT,
    )
}

fn select(selector: &mut ZoomPlanSelector, frame: u64, zoom: f64) -> SelectedPlan {
    selector
        .select(
            frame * FRAME_NS,
            view(zoom),
            valid_of(MAIN),
            SensorOrientation::Degrees90,
        )
        .expect("план")
}

/// Автомат: движение — широкий сразу, покой `300 мс` — чёткий, джиттер внутри допуска не переключает, новое
/// движение — широкий в тот же кадр. Счётчик переключений растёт ровно на каждую смену.
#[test]
fn selector_goes_wide_when_moving_and_sharp_after_rest_without_flapping_on_jitter() {
    let mut selector = selector((1920, 1080));
    let mut frame = 0;
    // 1.0×: широкий, переключений нет.
    for _ in 0..10 {
        assert_eq!(select(&mut selector, frame, 1.0).kind, PlanKind::Wide);
        frame += 1;
    }
    assert_eq!(selector.switches(), 0);
    // Жест 1.0× → 2.0×: каждый кадр зум меняется на 3% — всегда широкий.
    let mut zoom = 1.0;
    while zoom < 1.9 {
        zoom *= 1.03_f64;
        assert_eq!(
            select(&mut selector, frame, zoom).kind,
            PlanKind::Wide,
            "в движении зум {zoom}"
        );
        frame += 1;
    }
    // Жест кончился резким остановом на 2.0×: покой отсчитывается с первого кадра на 2.0×.
    // Покой: 250 мс — ещё широкий, к 300 мс — чёткий; ровно одно переключение.
    let rest_start = frame;
    let mut first_sharp = None;
    for step in 0..40 {
        let selected = select(&mut selector, rest_start + step, 2.0);
        if selected.kind == PlanKind::Sharp && first_sharp.is_none() {
            first_sharp = Some(step);
        }
    }
    let first_sharp = first_sharp.expect("после покоя включается чёткий план");
    let rested_ms = first_sharp as f64 * FRAME_NS as f64 / 1e6;
    assert!(
        (300.0..=300.0 + 17.0).contains(&rested_ms),
        "чёткий план включился через {rested_ms:.0} мс покоя"
    );
    assert_eq!(selector.switches(), 1);
    frame = rest_start + 40;
    // Джиттер зума ±0.5% (в допуске): остаёмся на чётком, переключений нет.
    for step in 0..30 {
        let jitter = if step % 2 == 0 { 1.005 } else { 0.995 };
        assert_eq!(
            select(&mut selector, frame, 2.0 * jitter).kind,
            PlanKind::Sharp,
            "джиттер {step}"
        );
        frame += 1;
    }
    assert_eq!(selector.switches(), 1, "джиттер не переключал планы");
    // Зум тронулся (жест наружу): широкий в тот же кадр.
    assert_eq!(select(&mut selector, frame, 1.8).kind, PlanKind::Wide);
    assert_eq!(selector.switches(), 2);
}

/// Зум-аут из чёткого плана: на каждом шаге жеста окно зума целиком лежит в поле ДЕЙСТВУЮЩЕГО плана кадра — за
/// обработанную область не выходим ни на одном кадре (проверка геометрией, не вызовом).
#[test]
fn zooming_out_of_the_sharp_plan_never_shows_unprocessed_area() {
    let area = area(StabilizationMode::Standard, HorizonBehavior::Disabled, (1920, 1080));
    let mut selector = ZoomPlanSelector::new(area, ZoomPlanConfig::PRODUCT);
    let mut frame = 0;
    for _ in 0..40 {
        select(&mut selector, frame, 2.0);
        frame += 1;
    }
    assert_eq!(select(&mut selector, frame, 2.0).kind, PlanKind::Sharp);
    let mut zoom: f64 = 2.0;
    while zoom > 1.0 {
        zoom = (zoom / 1.04_f64).max(1.0);
        frame += 1;
        let selected = select(&mut selector, frame, zoom);
        let window = window_rect(area, view(zoom));
        assert!(
            contains(selected.plan.source_crop, window),
            "зум {zoom:.3} ({:?}): окно {window:?} вне поля {:?}",
            selected.kind,
            selected.plan.source_crop
        );
    }
}

/// В `4K` планы по зуму не переключаются вовсе: чёткого плана нет.
#[test]
fn four_k_never_switches_plans_by_zoom() {
    let mut selector = selector((3840, 2160));
    for frame in 0..200 {
        let zoom = if frame < 50 {
            1.0 + f64::from(frame as u32) * 0.04
        } else {
            3.0
        };
        assert_eq!(select(&mut selector, frame, zoom).kind, PlanKind::Wide);
    }
    assert_eq!(selector.switches(), 0);
}

/// Смена камеры (другая полезная область) сбрасывает покой: на новой камере чёткий план включается только после
/// собственных `300 мс`, а старый чёткий план не переезжает на неё.
#[test]
fn a_lens_switch_restarts_the_rest_timer() {
    let mut selector = selector((1920, 1080));
    for frame in 0..40 {
        select(&mut selector, frame, 2.0);
    }
    assert_eq!(select(&mut selector, 40, 2.0).kind, PlanKind::Sharp);
    let other = valid_of(PixelSize::new(4000, 3000));
    let selected = selector
        .select(41 * FRAME_NS, view(2.0), other, SensorOrientation::Degrees90)
        .expect("план");
    assert_eq!(selected.kind, PlanKind::Wide, "новая камера начинает с широкого плана");
}

/// Начало RAW-сцены (E99): после сброса покоя автомат ведёт себя как свежий — чёткий план, набранный до сцены, уходит,
/// а покой отсчитывается с нуля; счётчик смен (диагностика) остаётся.
#[test]
fn a_scene_start_forgets_the_rest_and_counts_it_again_from_zero() {
    let mut phone = selector((1920, 1080));
    for frame in 0..40 {
        select(&mut phone, frame, 2.0);
    }
    assert_eq!(
        select(&mut phone, 40, 2.0).kind,
        PlanKind::Sharp,
        "до сцены чёткий план набран"
    );
    let switches_before_scene = phone.switches();

    phone.restart_rest_memory();

    // Свежий автомат на тех же кадрах сцены (номера кадров продолжаются: покой считается по времени, а не по номеру).
    let mut fresh = selector((1920, 1080));
    for scene_frame in 0..40 {
        let from_phone = select(&mut phone, 41 + scene_frame, 2.0);
        let from_fresh = select(&mut fresh, 41 + scene_frame, 2.0);
        assert_eq!(from_phone.kind, from_fresh.kind, "кадр сцены {scene_frame}");
    }
    assert_eq!(
        select(&mut phone, 81, 2.0).kind,
        PlanKind::Sharp,
        "после собственных 300 мс покоя чёткий план возвращается"
    );
    assert!(
        phone.switches() >= switches_before_scene,
        "счётчик смен диагностики не обнулён"
    );
}

/// Сразу после сброса первый кадр сцены идёт широким планом, хотя до сброса автомат стоял на чётком.
#[test]
fn the_first_scene_frame_after_the_reset_is_wide_even_after_a_long_rest() {
    let mut selector = selector((1920, 1080));
    for frame in 0..60 {
        select(&mut selector, frame, 2.0);
    }
    assert_eq!(select(&mut selector, 60, 2.0).kind, PlanKind::Sharp);
    selector.restart_rest_memory();
    assert_eq!(select(&mut selector, 61, 2.0).kind, PlanKind::Wide);
}
