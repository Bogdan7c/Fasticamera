//! Книга планов кадров: план выбирается при приёме и возвращается кадру при выдаче, а не пересчитывается.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use video_contract::{HorizonBehavior, StabilizationMode};
use video_stabilization::{FramingPolicy, HorizonLevelingCropPolicy, ProcessingFieldRequest};

use super::*;
use crate::video_zoom_plan::PlanKind;
use crate::vulkan_backend::camera::pipelines::video_chain::VideoChainWarpMode;

const FRAME_NS: u64 = 16_666_667;

fn valid_area() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    }
}

fn spec_1080p(zoom_planning: ZoomPlanning) -> VideoChainSpec {
    VideoChainSpec {
        target_extent: vk::Extent2D {
            width: 1920,
            height: 1080,
        },
        fps: 60,
        stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
        field_request: ProcessingFieldRequest {
            mode: StabilizationMode::Standard,
            horizon_behavior: HorizonBehavior::Disabled,
            leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            framing: FramingPolicy::FullFieldOfView,
        },
        warp_mode: VideoChainWarpMode::Enabled,
        zoom_planning,
    }
}

fn view(zoom: f64) -> ZoomView {
    ZoomView {
        zoom,
        window_center: (2048.0, 1515.0),
    }
}

fn ingest(book: &mut FramePlanBook, spec: VideoChainSpec, frame: u64, zoom: f64) -> SelectedPlan {
    book.select_at_ingest(
        spec,
        frame * FRAME_NS,
        view(zoom),
        valid_area(),
        SensorOrientation::Degrees90,
    )
    .expect("план")
}

/// Кадры A (широкий, зум ещё двигался) и B (чёткий, зум устоялся) принимаются подряд; выдача идёт позже и по порядку.
/// Каждый кадр получает ТОТ план, что выбран при его приёме, хотя автомат к выдаче уже в другом состоянии.
#[test]
fn emit_returns_the_plan_chosen_at_ingest_even_after_the_selector_moved_on() {
    let mut book = FramePlanBook::default();
    let spec = spec_1080p(ZoomPlanning::SharpOnSettle);
    let wide = ingest(&mut book, spec, 0, 2.0);
    assert_eq!(wide.kind, PlanKind::Wide);
    for frame in 1..40 {
        ingest(&mut book, spec, frame, 2.0);
    }
    let sharp = ingest(&mut book, spec, 40, 2.0);
    assert_eq!(sharp.kind, PlanKind::Sharp);
    assert_eq!(book.take_for_emit(0), Some(wide), "кадр 0 — широкий, как при приёме");
    assert_eq!(
        book.take_for_emit(40 * FRAME_NS),
        Some(sharp),
        "кадр 40 — чёткий, как при приёме"
    );
    assert_eq!(book.take_for_emit(40 * FRAME_NS), None, "выданный план из книги ушёл");
    assert_eq!(
        book.take_for_emit(999),
        None,
        "кадр без приёма плана не получает (вызывающий берёт широкий)"
    );
}

/// Цепочка без чётких планов (кадр фото у QuickTake) остаётся на широком плане при любом зуме.
#[test]
fn a_wide_only_chain_never_goes_sharp() {
    let mut book = FramePlanBook::default();
    let spec = spec_1080p(ZoomPlanning::WideOnly);
    for frame in 0..60 {
        assert_eq!(ingest(&mut book, spec, frame, 2.0).kind, PlanKind::Wide);
    }
    assert_eq!(book.switches(), 0);
}

/// Новая спецификация цепочки (другой файл) пересоздаёт автомат: прежние планы и покой не переезжают.
#[test]
fn a_new_chain_spec_restarts_the_selector_and_forgets_pending_plans() {
    let mut book = FramePlanBook::default();
    let spec = spec_1080p(ZoomPlanning::SharpOnSettle);
    for frame in 0..40 {
        ingest(&mut book, spec, frame, 2.0);
    }
    assert_eq!(ingest(&mut book, spec, 40, 2.0).kind, PlanKind::Sharp);
    let other = VideoChainSpec {
        target_extent: vk::Extent2D {
            width: 1280,
            height: 720,
        },
        ..spec
    };
    assert_eq!(
        ingest(&mut book, other, 41, 2.0).kind,
        PlanKind::Wide,
        "покой отсчитывается заново"
    );
    assert_eq!(book.take_for_emit(0), None, "планы прежней цепочки забыты");
    assert_eq!(book.switches(), 0);
}

/// Кадр вне книги (заполнитель, повтор кадра фронталки) на чётком плане берёт ЧЁТКИЙ план соседей, а не широкий:
/// иначе посреди чёткого стояла бы сетка другого шага и история шумодава ездила бы туда и обратно.
#[test]
fn a_frame_outside_the_book_takes_the_plan_of_its_neighbours_not_the_wide_default() {
    let mut book = FramePlanBook::default();
    let spec = spec_1080p(ZoomPlanning::SharpOnSettle);
    assert_eq!(
        book.neighbour_plan(valid_area(), SensorOrientation::Degrees90),
        None,
        "соседей ещё нет: вызывающий берёт широкий план по спецификации"
    );
    for frame in 0..40 {
        ingest(&mut book, spec, frame, 2.0);
    }
    let sharp = ingest(&mut book, spec, 40, 2.0);
    assert_eq!(sharp.kind, PlanKind::Sharp);
    assert_eq!(
        book.neighbour_plan(valid_area(), SensorOrientation::Degrees90),
        None,
        "принятый, но ещё не выданный кадр соседом не считается"
    );
    assert_eq!(book.take_for_emit(40 * FRAME_NS), Some(sharp));
    assert_eq!(
        book.neighbour_plan(valid_area(), SensorOrientation::Degrees90),
        Some(sharp),
        "кадр восстановления ложится в чёткую сетку выданного соседа"
    );
    assert_ne!(
        book.neighbour_plan(valid_area(), SensorOrientation::Degrees90)
            .map(|selected| selected.plan),
        spec.plan_for(valid_area(), SensorOrientation::Degrees90).ok(),
        "контроль: широкий план спецификации — другая сетка"
    );
}

/// Сосед из другого потока (иная ориентация или поле вне новой полезной области) кадру не подходит; снятие взвода и
/// новая спецификация цепочки забывают соседа.
#[test]
fn a_neighbour_plan_is_not_lent_across_streams_or_after_the_chain_is_rearmed() {
    let mut book = FramePlanBook::default();
    let spec = spec_1080p(ZoomPlanning::SharpOnSettle);
    for frame in 0..41 {
        ingest(&mut book, spec, frame, 2.0);
    }
    assert!(book.take_for_emit(40 * FRAME_NS).is_some());
    assert_eq!(
        book.neighbour_plan(valid_area(), SensorOrientation::Degrees270),
        None,
        "камера с другой ориентацией (переворот) — прежняя сетка не подходит"
    );
    let smaller = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(1024, 768),
    };
    assert_eq!(
        book.neighbour_plan(smaller, SensorOrientation::Degrees90),
        None,
        "поле плана не лежит в полезной области другого потока"
    );
    book.clear();
    assert_eq!(book.neighbour_plan(valid_area(), SensorOrientation::Degrees90), None);
}

/// Плитки статистики видео покрывают поле плана (у широкого и чёткого оно разное), а замер идёт по окну зума: у обоих
/// планов одно и то же видимое окно, разная лишь сетка. Без этого замер AE прыгал бы на смене плана.
#[test]
fn statistics_coverage_follows_the_plan_field_while_the_visible_window_stays_the_zoom_window() {
    use crate::vulkan_backend::camera::exposure::StatisticsCoverage;
    let mut book = FramePlanBook::default();
    let spec = spec_1080p(ZoomPlanning::SharpOnSettle);
    let wide = ingest(&mut book, spec, 0, 2.0);
    for frame in 1..40 {
        ingest(&mut book, spec, frame, 2.0);
    }
    let sharp = ingest(&mut book, spec, 40, 2.0);
    let window = PixelRect {
        left: 1024,
        top: 768,
        size: PixelSize::new(2048, 1536),
    };
    let on_wide = StatisticsCoverage::of_frame(Some(&wide.plan), window);
    let on_sharp = StatisticsCoverage::of_frame(Some(&sharp.plan), window);
    assert_eq!(
        (on_wide.grid, on_sharp.grid),
        (wide.plan.source_crop, sharp.plan.source_crop)
    );
    assert_ne!(on_wide.grid, on_sharp.grid, "поля планов разные");
    assert_eq!(
        (on_wide.visible, on_sharp.visible),
        (window, window),
        "видимое окно от плана не зависит"
    );
    assert_eq!(
        StatisticsCoverage::of_frame(None, window),
        StatisticsCoverage::whole_grid_visible(window),
        "кадр без плана сетки: статистика ровно по видимому окну"
    );
}

/// Зум и центр вида считаются от кадрирования приложения: `2×` вокруг оптической оси даёт зум 2.0 и центр окна.
#[test]
fn zoom_view_reads_the_zoom_and_the_window_center_from_the_framed_crop() {
    let crop = ViewfinderCrop {
        aspect: CropAspect::SIXTEEN_BY_NINE,
        zoom: ZoomFactor::new(2.0).unwrap(),
        center: CropCenter::BufferPixel { x: 2048.0, y: 1515.0 },
    };
    let window = crop.resolve(valid_area()).unwrap();
    let view = zoom_view_of(&crop, valid_area(), window);
    assert!((view.zoom - 2.0).abs() < 0.01, "зум {}", view.zoom);
    assert!((view.window_center.0 - 2048.0).abs() <= 2.0 && (view.window_center.1 - 1515.0).abs() <= 2.0);
    let unit = ViewfinderCrop {
        zoom: ZoomFactor::NONE,
        ..crop
    };
    let unit_view = zoom_view_of(&unit, valid_area(), unit.resolve(valid_area()).unwrap());
    assert!((unit_view.zoom - 1.0).abs() < 1e-6);
}
