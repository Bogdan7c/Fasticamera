//! Смена режима стабилизации видеопути поверх настоящего `VulkanDisplayBackend` (RADV), сессия `11a`, пакет `P1`:
//! область обработки видео идёт за режимом (`Off` < `Standard` < `Action` < `Horizon Leveling`), смена вне записи
//! пересобирает цепочку (один раз на смену, без роста объектов GPU), в записи режим заперт.
//!
//! Область читается из ДИАГНОСТИКИ (`video_processed_extent`): это то, что цепочка реально обработала по плану кадра.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use camera_contract::geometry::SensorOrientation;
use lens_flip_rig::ENCODER_EXTENT;
use live_orientation_rig::{Bench, LOOK_AHEAD, stabilized_spec};
use render_loop::viewfinder::{
    StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeCommand, VideoProbeCommandOutcome,
    VideoStabilizationAttachConfig,
};
use video_contract::{HorizonBehavior, StabilizationMode};
use video_path_rig::arm;
use video_stabilization::{HorizonLevelingCropPolicy, VideoOrientationHint};

/// Сенсор проверок области обработки: достаточно большой, чтобы поля режимов не упирались в границы кадра по высоте.
const AREA_SENSOR: camera_contract::geometry::PixelSize = camera_contract::geometry::PixelSize::new(2048, 1536);

/// Взвод с режимом стабилизации `mode` (`Standard`/`Action`/`Horizon`) без запаса пробы: поле выводит сама цепочка.
fn mode_spec(mode: StabilizationMode, horizon_behavior: HorizonBehavior) -> VideoArmSpec {
    let stabilized = stabilized_spec(VideoOrientationHint::Landscape0);
    let StabilizationRequest::Active(config) = stabilized.stabilization else {
        panic!("стенд стабилизации должен быть активным");
    };
    VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization: StabilizationRequest::Active(VideoStabilizationAttachConfig {
            mode,
            horizon_behavior,
            horizon_crop_policy: HorizonLevelingCropPolicy::FixedScale,
            ..config
        }),
        ..stabilized
    }
}

/// Взвод без стабилизации: поле — окно файла с каймой.
fn unstabilized_spec() -> VideoArmSpec {
    VideoArmSpec {
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization: StabilizationRequest::Off,
        ..stabilized_spec(VideoOrientationHint::Landscape0)
    }
}

/// Область обработки (пиксели сенсора) на сенсоре `AREA_SENSOR` для файла `ENCODER_EXTENT`, посчитанная независимо
/// от пути взвода: по формуле владельца стабилизации через общую `VideoProcessingArea`.
fn expected_processed_extent(request: video_stabilization::ProcessingFieldRequest) -> (u32, u32) {
    let area = render_loop::video_processing_area::VideoProcessingArea {
        request,
        chain_extent: ash::vk::Extent2D {
            width: ENCODER_EXTENT.width,
            height: ENCODER_EXTENT.height,
        },
        extra_margin_cells: (0, 0),
    };
    let plan = area
        .plan(
            camera_contract::geometry::PixelRect {
                left: 0,
                top: 0,
                size: AREA_SENSOR,
            },
            SensorOrientation::Degrees90,
        )
        .expect("план области");
    (plan.output_cells.width * 2, plan.output_cells.height * 2)
}

fn request_of(
    mode: StabilizationMode,
    horizon_behavior: HorizonBehavior,
) -> video_stabilization::ProcessingFieldRequest {
    video_stabilization::ProcessingFieldRequest {
        mode,
        horizon_behavior,
        leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        framing: video_stabilization::FramingPolicy::FullFieldOfView,
    }
}

/// Область обработки, которую цепочка сообщила по последнему кадру.
///
/// Область появляется, когда цепочка подготовила кадр камеры. Поданный кадр подготовлен не на каждом тике (тик может
/// не взять кадр, пока GPU заканчивает прошлый показ), поэтому, пока области нет, подаются новые кадры — но не больше
/// `PROCESSED_EXTENT_TICK_LIMIT`: цепочка, которая так и не сообщила область, остаётся провалом теста.
fn processed_extent(bench: &mut Bench) -> (u32, u32) {
    for _ in 0..PROCESSED_EXTENT_TICK_LIMIT {
        if let Some(extent) = bench.probe().video_processed_extent {
            return (extent.width, extent.height);
        }
        bench.drive(1);
    }
    panic!("за {PROCESSED_EXTENT_TICK_LIMIT} кадров цепочка не сообщила область обработки");
}

/// Сколько кадров подать в ожидании области обработки (с большим запасом против нескольких пропущенных тиков).
const PROCESSED_EXTENT_TICK_LIMIT: usize = 64;

/// (6) Смена режима стабилизации вне записи пересобирает цепочку, а область обработки идёт за режимом:
/// без стабилизации — самая узкая, `Standard` шире, `Action` ещё шире, `Horizon Leveling` — весь сенсор.
/// Возврат в тот же режим не пересобирает; после кругов смен объекты GPU не копятся.
#[test]
fn changing_the_stabilization_mode_rebuilds_the_chain_and_the_processed_area_follows_the_mode() {
    let Some(mut bench) = Bench::start_with_sensor(AREA_SENSOR) else {
        return;
    };
    let off = (
        unstabilized_spec(),
        request_of(StabilizationMode::Off, HorizonBehavior::Disabled),
    );
    let standard = (
        mode_spec(StabilizationMode::Standard, HorizonBehavior::Disabled),
        request_of(StabilizationMode::Standard, HorizonBehavior::Disabled),
    );
    let action = (
        mode_spec(StabilizationMode::Action, HorizonBehavior::Disabled),
        request_of(StabilizationMode::Action, HorizonBehavior::Disabled),
    );
    let horizon = (
        mode_spec(StabilizationMode::Horizon, HorizonBehavior::Leveling),
        request_of(StabilizationMode::Horizon, HorizonBehavior::Leveling),
    );

    arm(&mut bench.backend, standard.0);
    bench.drive(LOOK_AHEAD + 2);
    let standard_area = processed_extent(&mut bench);
    assert_eq!(standard_area, expected_processed_extent(standard.1), "Standard");

    // Круг смен режима: каждая смена — одна пересборка, область — по режиму. Первые два круга прогревают кэши режимов
    // (буферы слотов режимов выходят на плато), третий — доказывает, что дальше объекты GPU не копятся.
    let mut builds = bench.probe().video_path_builds;
    let mut areas = std::collections::HashMap::new();
    let mut objects_after_first_circle = None;
    for circle in 0..3 {
        for (name, (spec, request)) in [
            ("Action", action),
            ("Off", off),
            ("Horizon", horizon),
            ("Standard", standard),
        ] {
            assert_eq!(
                bench.command(VideoProbeCommand::Arm(spec)),
                VideoProbeCommandOutcome::Applied,
                "{name}"
            );
            builds += 1;
            bench.drive(LOOK_AHEAD + 2);
            assert_eq!(
                bench.probe().video_path_builds,
                builds,
                "{name}: одна пересборка на смену режима"
            );
            let area = processed_extent(&mut bench);
            assert_eq!(
                area,
                expected_processed_extent(request),
                "{name}: область не за режимом"
            );
            areas.insert(name, area);
        }
        if circle == 1 {
            // Отложенное удаление старой цепочки уходит за несколько кадров: снимок берём после них.
            bench.drive_and_settle(8);
            objects_after_first_circle = Some(bench.backend.context().live_objects());
        }
    }
    bench.drive_and_settle(8);
    let height = |name: &str| areas[name].1;
    assert!(
        height("Off") < height("Standard")
            && height("Standard") < height("Action")
            && height("Action") < height("Horizon"),
        "область растёт с режимом: Off < Standard < Action < Horizon, получено {areas:?}"
    );
    assert_eq!(
        areas["Standard"], standard_area,
        "возврат в Standard даёт прежнюю область"
    );
    assert_eq!(
        Some(bench.backend.context().live_objects()),
        objects_after_first_circle,
        "третий круг смен режима не копит объекты GPU"
    );

    // Тот же режим повторно: ничего не пересобирается.
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(standard.0)),
        VideoProbeCommandOutcome::Applied
    );
    assert_eq!(bench.probe().video_path_builds, builds);
    bench.finish();
}

/// (7) В записи режим стабилизации заперт: смена — отказ без пересборки, область прежняя; после стопа смена проходит.
#[test]
fn changing_the_stabilization_mode_during_recording_is_rejected_and_works_after_stop() {
    let Some(mut bench) = Bench::start_with_sensor(AREA_SENSOR) else {
        return;
    };
    let standard = mode_spec(StabilizationMode::Standard, HorizonBehavior::Disabled);
    let action = mode_spec(StabilizationMode::Action, HorizonBehavior::Disabled);
    arm(&mut bench.backend, standard);
    bench.drive(2);
    assert_eq!(
        bench.attach_with_file_orientation(&standard, VideoOrientationHint::Landscape0),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(LOOK_AHEAD + 2);
    let builds = bench.probe().video_path_builds;
    let area_before = processed_extent(&mut bench);

    let VideoProbeCommandOutcome::Rejected { reason } = bench.command(VideoProbeCommand::Arm(action)) else {
        panic!("смена режима в записи обязана быть отказом");
    };
    assert!(reason.contains("идёт запись"), "{reason}");
    bench.drive(2);
    assert_eq!(bench.probe().video_path_builds, builds, "отказ ничего не пересобрал");
    assert_eq!(
        processed_extent(&mut bench),
        area_before,
        "область в записи не менялась"
    );

    bench.stop_normally();
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(action)),
        VideoProbeCommandOutcome::Applied
    );
    bench.drive(3);
    assert_eq!(bench.probe().video_path_builds, builds + 1);
    assert_eq!(
        processed_extent(&mut bench),
        expected_processed_extent(request_of(StabilizationMode::Action, HorizonBehavior::Disabled))
    );
    assert_ne!(
        processed_extent(&mut bench),
        area_before,
        "после стопа область сменилась на область Action"
    );
    bench.finish();
}

/// Кадрировка «точка в точку» (`4K` на `50/60 к/с`, решение владельца 10.12.2026) на настоящем бэкенде: спецификация
/// с `SensorPixelExact` даёт цепочке поле «окно ровно в файл + кайма» (на тестовом сенсоре — окно 480×270 пикселей
/// сенсора, поле 496×286), а полный угол обзора — широкое окно, ужатое до файла (поле 480×286). Смена кадрировки (как `4K30 ↔ 4K60`) — одна пересборка
/// цепочки; тот же взвод повторно — ни одной; объекты GPU не копятся.
#[test]
fn pixel_exact_framing_narrows_the_processed_field_and_switching_it_rebuilds_the_chain_once() {
    let Some(mut bench) = Bench::start_with_sensor(AREA_SENSOR) else {
        return;
    };
    let full = unstabilized_spec();
    let exact = VideoArmSpec {
        framing: video_stabilization::FramingPolicy::SensorPixelExact,
        ..full
    };
    let exact_request = video_stabilization::ProcessingFieldRequest {
        framing: video_stabilization::FramingPolicy::SensorPixelExact,
        ..request_of(StabilizationMode::Off, HorizonBehavior::Disabled)
    };
    assert_eq!(
        expected_processed_extent(exact_request),
        (ENCODER_EXTENT.width + 16, ENCODER_EXTENT.height + 16),
        "независимая формула: окно 1:1 к файлу плюс кайма 8 px"
    );

    arm(&mut bench.backend, full);
    bench.drive(3);
    let wide_area = processed_extent(&mut bench);
    assert_eq!(
        wide_area,
        expected_processed_extent(request_of(StabilizationMode::Off, HorizonBehavior::Disabled))
    );
    let mut builds = bench.probe().video_path_builds;
    let mut objects_after_first_circle = None;
    // Три круга прогревают кэши кадрировок (буферы выходят на плато), следующие два доказывают: дальше не копится.
    for circle in 0..5 {
        for (name, spec, expected) in [
            ("exact", exact, expected_processed_extent(exact_request)),
            ("full", full, wide_area),
        ] {
            assert_eq!(
                bench.command(VideoProbeCommand::Arm(spec)),
                VideoProbeCommandOutcome::Applied,
                "{name}"
            );
            builds += 1;
            bench.drive(3);
            assert_eq!(
                bench.probe().video_path_builds,
                builds,
                "{name}: одна пересборка на смену кадрировки"
            );
            assert_eq!(processed_extent(&mut bench), expected, "{name}: поле не за кадрировкой");
        }
        if circle == 2 {
            // Отложенное удаление старой цепочки уходит за несколько кадров: снимок берём после них.
            bench.drive_and_settle(8);
            objects_after_first_circle = Some(bench.backend.context().live_objects());
        }
    }
    assert_ne!(
        expected_processed_extent(exact_request),
        wide_area,
        "кадрировка меняет поле обработки (на этом сенсоре — по ширине: окно 1:1 против ужатого широкого окна)"
    );
    bench.drive_and_settle(8);
    assert_eq!(
        Some(bench.backend.context().live_objects()),
        objects_after_first_circle,
        "после прогрева круги смен кадрировки не копят объекты GPU"
    );
    assert_eq!(
        bench.command(VideoProbeCommand::Arm(full)),
        VideoProbeCommandOutcome::Applied
    );
    assert_eq!(
        bench.probe().video_path_builds,
        builds,
        "тот же взвод повторно ничего не пересобирает"
    );
    bench.finish();
}
