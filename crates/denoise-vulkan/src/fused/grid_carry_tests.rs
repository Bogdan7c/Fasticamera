//! Тесты геометрии переноса памяти между сетками: решение «переносить / начать заново» и сам перенос.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
use denoise_model::alignment::PlanePoint;

use super::{
    CarriedFrames, GridCarry, GridChangeAction, GridChangePolicy, GridPlacement, MAX_STEP_RATIO, resolve_grid_change,
};

/// Сетка: окно сенсора `(left, top, width, height)`, размер в ячейках и шаг чтения (пикселей сенсора на пиксель плоскости).
fn grid(crop: (u32, u32, u32, u32), cells: (u32, u32), step: f64) -> GridPlacement {
    GridPlacement {
        source_crop: PixelRect {
            left: crop.0,
            top: crop.1,
            size: PixelSize::new(crop.2, crop.3),
        },
        output_cells: vk::Extent2D {
            width: cells.0,
            height: cells.1,
        },
        sensor_px_per_plane_px: (step, step),
    }
}

fn carry_policy(frames: f32) -> GridChangePolicy {
    GridChangePolicy::CarryHistory {
        carried: CarriedFrames::new(frames).expect("допустимый предел"),
    }
}

/// Широкая сетка режима `512×384` с шагом `1.6` и чёткая вокруг центра `256×192` с шагом `1.0`.
fn wide_and_sharp() -> (GridPlacement, GridPlacement) {
    (
        grid((0, 0, 512, 384), (160, 120), 1.6),
        grid((128, 96, 256, 192), (128, 96), 1.0),
    )
}

fn carry_of(action: GridChangeAction) -> GridCarry {
    match action {
        GridChangeAction::Carry(carry) => carry,
        other => panic!("ожидался перенос памяти, получено {other:?}"),
    }
}

#[test]
fn carried_frames_accept_only_finite_values_the_count_map_can_hold() {
    assert!(CarriedFrames::new(2.0).is_some());
    assert_eq!(CarriedFrames::new(4.0), Some(CarriedFrames::SOFT_REBASE));
    for bad in [0.5, 0.0, -1.0, f32::NAN, f32::INFINITY, 1.0e6] {
        assert!(CarriedFrames::new(bad).is_none(), "{bad} не должен приниматься");
    }
}

#[test]
fn an_unchanged_grid_or_the_first_written_frame_leaves_memory_alone() {
    let (wide, sharp) = wide_and_sharp();
    for policy in [GridChangePolicy::RestartMemory, carry_policy(2.0)] {
        assert_eq!(
            resolve_grid_change(policy, Some(&wide), Some(&wide), true),
            GridChangeAction::Unchanged,
            "та же сетка"
        );
        assert_eq!(
            resolve_grid_change(policy, None, Some(&sharp), false),
            GridChangeAction::Unchanged,
            "памяти ещё нет: сменившаяся сетка её не рушит"
        );
    }
}

#[test]
fn the_default_policy_restarts_memory_on_a_grid_change_like_the_viewfinder_does() {
    let (wide, sharp) = wide_and_sharp();
    assert_eq!(GridChangePolicy::default(), GridChangePolicy::RestartMemory);
    assert_eq!(
        resolve_grid_change(GridChangePolicy::default(), Some(&wide), Some(&sharp), true),
        GridChangeAction::RestartMemory
    );
}

#[test]
fn carrying_maps_new_plane_points_onto_the_same_scene_points_of_the_previous_grid() {
    let (wide, sharp) = wide_and_sharp();
    let carry = carry_of(resolve_grid_change(carry_policy(2.0), Some(&wide), Some(&sharp), true));
    assert_eq!(carry.previous_cells, (160, 120));
    assert_eq!(carry.carried, CarriedFrames::new(2.0).expect("предел"));
    // Угол чёткой сетки лежит на сенсоре в (128, 96); в плоскости широкой (шаг 1.6) это (80, 60).
    let corner = carry
        .new_to_previous
        .map(PlanePoint { x: 0.0, y: 0.0 })
        .expect("точка в плоскости");
    assert!(
        (corner.x - 80.0).abs() < 1e-9 && (corner.y - 60.0).abs() < 1e-9,
        "угол {corner:?}"
    );
    // Точка (256, 192) плоскости чёткой сетки — сенсор (384, 288) — в плоскости широкой (240, 180).
    let far = carry
        .new_to_previous
        .map(PlanePoint { x: 256.0, y: 192.0 })
        .expect("точка в плоскости");
    assert!(
        (far.x - 240.0).abs() < 1e-9 && (far.y - 180.0).abs() < 1e-9,
        "дальний угол {far:?}"
    );
}

#[test]
fn carrying_back_to_the_wide_grid_is_the_inverse_map() {
    let (wide, sharp) = wide_and_sharp();
    let forward = carry_of(resolve_grid_change(carry_policy(2.0), Some(&wide), Some(&sharp), true));
    let backward = carry_of(resolve_grid_change(carry_policy(2.0), Some(&sharp), Some(&wide), true));
    assert_eq!(backward.previous_cells, (128, 96));
    let point = PlanePoint { x: 100.0, y: 70.0 };
    let there = backward.new_to_previous.map(point).expect("туда");
    let back = forward.new_to_previous.map(there).expect("обратно");
    assert!(
        (back.x - point.x).abs() < 1e-9 && (back.y - point.y).abs() < 1e-9,
        "{back:?}"
    );
}

#[test]
fn grids_that_barely_overlap_or_change_the_step_too_much_restart_memory() {
    let (wide, _) = wide_and_sharp();
    let elsewhere = grid((600, 0, 256, 192), (128, 96), 1.0);
    assert_eq!(
        resolve_grid_change(carry_policy(2.0), Some(&wide), Some(&elsewhere), true),
        GridChangeAction::RestartMemory,
        "окна не пересекаются"
    );
    let too_fine = grid((128, 96, 64, 48), (32, 24), 1.6 / (MAX_STEP_RATIO + 1.0));
    assert_eq!(
        resolve_grid_change(carry_policy(2.0), Some(&wide), Some(&too_fine), true),
        GridChangeAction::RestartMemory,
        "шаг изменился больше допустимого"
    );
}

#[test]
fn a_grid_without_a_preview_plan_cannot_be_carried() {
    let (wide, _) = wide_and_sharp();
    assert_eq!(
        resolve_grid_change(carry_policy(2.0), Some(&wide), None, true),
        GridChangeAction::RestartMemory
    );
    assert_eq!(
        resolve_grid_change(carry_policy(2.0), None, Some(&wide), true),
        GridChangeAction::RestartMemory
    );
}
