//! Экспозиция кадра для замера (14q): метка из результата самого кадра, раздельные причины пропуска и то, что
//! замер в рендере действительно приводит кадр к EV 0 по ЕГО метке.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение — сигнал провала"
)]

use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::ExposureStamp;
use isp_model::statistics::{AwbStatistics, AwbTile};

use super::*;
use crate::vulkan_backend::camera::exposure::test_support::{
    CELLS, Harness, UNIT_EXPOSURE, gray_tile, grid, missing_frame, new_stream, stamped_frame_at, uniform_scene,
};

fn at_ev(ev: f32) -> ExposureStamp {
    ExposureStamp::FromTarget {
        compensation: ExposureBias::from_ev(ev).unwrap(),
    }
}

/// Окно ≈ 45 % кадра за белым (все ячейки плитки пересвечены), остальное тёмное: замер просит ВЫШЕ кадра,
/// поэтому в полосе частичного пересвета держится произведение кадра («вверх нельзя»).
fn backlit_window_scene() -> AwbStatistics {
    let blown = AwbTile {
        sum_r: 0,
        sum_g: 0,
        sum_b: 0,
        used_cells: 0,
        saturated_cells: CELLS,
    };
    let tiles = (0..768)
        .map(|index| {
            if (9..23).contains(&(index % 32)) {
                blown
            } else {
                gray_tile(0.004)
            }
        })
        .collect();
    AwbStatistics::from_tiles(grid(), tiles).unwrap()
}

#[test]
fn a_paired_frame_gives_its_own_product_and_its_own_stamp() {
    let passport = stamped_frame_at(
        &new_stream(),
        3,
        Some(UNIT_EXPOSURE),
        FrameExposureStamp::echoed(at_ev(-1.0)),
    );
    let product = super::super::frame_exposure_product(&passport);
    let stamp = frame_exposure_stamp(&passport);
    assert_eq!(stamp, FrameExposureStamp::echoed(at_ev(-1.0)));
    let frame = metered_frame_exposure(product, stamp).unwrap();
    assert_eq!(frame.stamp, at_ev(-1.0));
    assert!((frame.product.seconds_iso() - 1.0).abs() < 1e-9, "{frame:?}");
}

#[test]
fn a_paired_frame_without_a_stamp_is_skipped_as_no_exposure_stamp_not_as_no_pair() {
    let passport = stamped_frame_at(&new_stream(), 3, Some(UNIT_EXPOSURE), FrameExposureStamp::Lost);
    let product = super::super::frame_exposure_product(&passport);
    assert!(product.is_some(), "пара есть");
    assert_eq!(
        metered_frame_exposure(product, frame_exposure_stamp(&passport)),
        Err(SkippedMeasurement::NoExposureStamp)
    );
}

#[test]
fn a_missing_pair_is_skipped_as_no_pair_although_its_stamp_is_lost_too() {
    let passport = missing_frame(&new_stream(), 3);
    assert_eq!(frame_exposure_stamp(&passport), FrameExposureStamp::Lost);
    assert_eq!(
        metered_frame_exposure(
            super::super::frame_exposure_product(&passport),
            FrameExposureStamp::Lost
        ),
        Err(SkippedMeasurement::NoPairedExposure),
        "первая причина — нет пары"
    );
}

#[test]
fn frames_without_a_stamp_feed_no_measurement_and_are_counted_apart_from_unpaired_ones() {
    let mut harness = Harness::new();
    let scene = uniform_scene(0.15);
    for _ in 0..8 {
        harness.step_stamped(UNIT_EXPOSURE, FrameExposureStamp::Lost, &scene);
    }
    let counters = harness.runner.diagnostics().counters;
    assert_eq!(counters.skipped_no_exposure_stamp, 8, "{counters:?}");
    assert_eq!(counters.skipped_no_paired_exposure, 0, "{counters:?}");
    assert_eq!(counters.accepted, 0, "компенсацию последнего запроса не подставляем");
    assert!(harness.proposals.latest().is_none(), "без замера предложения нет");
}

#[test]
fn a_partially_clipped_frame_shot_at_minus_one_ev_is_held_at_its_zero_ev_exposure() {
    // Сам дефект 08a в рендере: кадр 1 с·ISO снят при EV −1, значит при EV 0 он был бы 2 с·ISO. «Вверх нельзя»
    // обязано держать 2 (движок умножит на 2^−1 и поставит те же 1), а не 1 — иначе каждый замер резал бы ступень.
    let scene = backlit_window_scene();
    let held_target = |stamp: ExposureStamp| {
        let mut harness = Harness::new();
        for _ in 0..40 {
            harness.step_stamped(UNIT_EXPOSURE, FrameExposureStamp::echoed(stamp), &scene);
        }
        let diagnostics = harness.runner.diagnostics();
        assert!(diagnostics.counters.accepted > 0, "{:?}", diagnostics.counters);
        harness.latest_target()
    };
    let at_zero = held_target(at_ev(0.0));
    let at_minus_one = held_target(at_ev(-1.0));
    let at_plus_one = held_target(at_ev(1.0));
    assert!((at_zero - 1.0).abs() < 0.02, "EV 0: цель {at_zero}");
    assert!((at_minus_one - 2.0).abs() < 0.04, "EV −1: цель {at_minus_one}");
    assert!((at_plus_one - 0.5).abs() < 0.01, "EV +1: цель {at_plus_one}");
}
