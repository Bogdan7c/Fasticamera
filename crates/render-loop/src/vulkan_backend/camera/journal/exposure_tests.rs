//! Записи `ae_frame`, `ae_metering`, `ae_tiles`, `white_frame` и действие `metering_period`: настоящий файл журнала
//! (`JournalProbe`), разбор строк, проверка того, что в них записано.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала"
)]

use camera_contract::auto_exposure::{
    ExposureAuthority, ExposureTrackingPause, MeasurementQuality, MeteredArea, ProposalConvergence,
};
use camera_contract::geometry::PixelSize;
use camera_contract::three_a::{AeAfLock, MeteringRegion, PointOfInterest, PointRequestId, SensorPoint};
use frame_journal::{JournalLayer, LayerSet};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::statistics::{AwbStatistics, AwbTile, TileGrid, tile_of_cell};
use serde_json::Value;

use super::*;
use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;
use crate::vulkan_backend::camera::statistics_schedule::StatisticsPlan;
use crate::vulkan_backend::camera::white_balance::applied::WhitePoint;

fn identity(sequence: u64) -> AwbFrameIdentity {
    AwbFrameIdentity {
        sequence,
        sensor_timestamp_nanos: 5_000 + i64::try_from(sequence).unwrap(),
        frame_number: None,
    }
}

fn layers(layer: JournalLayer) -> LayerSet {
    LayerSet::empty().with(layer)
}

/// Плитки, у которых каждое поле каждой плитки своё: перепутанный порядок или поле сразу видно.
fn distinct_tiles(grid: TileGrid) -> Vec<AwbTile> {
    (0..grid.columns * grid.rows)
        .map(|index| AwbTile {
            sum_r: index * 10 + 1,
            sum_g: index * 10 + 2,
            sum_b: index * 10 + 3,
            used_cells: index * 10 + 4,
            saturated_cells: index * 10 + 5,
        })
        .collect()
}

fn statistics_of(grid: TileGrid) -> AwbStatistics {
    AwbStatistics::from_tiles(grid, distinct_tiles(grid)).expect("плитки по сетке")
}

fn column(record: &Value, name: &str) -> Vec<u64> {
    record["zones"][name]
        .as_array()
        .unwrap_or_else(|| panic!("нет поля {name}: {record}"))
        .iter()
        .map(|value| value.as_u64().expect("число"))
        .collect()
}

// ---- ae_tiles ----

#[test]
fn ae_tiles_are_the_tiles_as_they_are_with_the_automation_grid_and_the_cell_extent() {
    let probe = JournalProbe::recording_with_layers("ae-tiles", layers(JournalLayer::Exposure), 8);
    let mut journal = RenderJournal::new(probe.sink());
    // Сетка автоматики 7×5 не совпадает с сеткой сводок журнала (8×8): запись несёт сетку автоматики.
    let grid = TileGrid { columns: 7, rows: 5 };
    journal.emit_ae_tiles(identity(9), 3, PixelSize::new(32, 24), &statistics_of(grid));
    let file = probe.finish();
    let summaries = file.of_kind("shader_summary");
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    let record = summaries[0];
    assert_eq!(record["stage"], "ae_tiles");
    assert_eq!(
        (record["seq"].as_u64(), record["sensor_ns"].as_i64()),
        (Some(9), Some(5_009))
    );
    assert_eq!(record["slot"], 3);
    assert_eq!(record["unit"], "cell");
    assert_eq!(record["grid"], serde_json::json!([7, 5]));
    assert_eq!(record["extent"], serde_json::json!([32, 24]));
    assert_eq!(record["group"], serde_json::json!([1, 1]));
    for (name, offset) in [
        ("sum_r", 1),
        ("sum_g", 2),
        ("sum_b", 3),
        ("used_cells", 4),
        ("saturated_cells", 5),
    ] {
        let expected: Vec<u64> = (0..35).map(|tile| tile * 10 + offset).collect();
        assert_eq!(column(record, name), expected, "{name}: числа плиток по строкам сетки");
    }
}

#[test]
fn zones_of_the_summary_formula_are_exactly_the_tiles_of_the_cell_formula_on_grids_that_do_not_divide_the_extent() {
    // Формула плитки статистики: плитка = ячейка · сетка / ячеек. Формула зон сводки при группе 1: зона `i` занимает
    // `[ceil(i·E/Z), ceil((i+1)·E/Z))`. Для записи `ae_tiles` они обязаны совпасть на любых размерах.
    let cases = [
        (TileGrid { columns: 32, rows: 24 }, (45_u32, 33_u32)),
        (TileGrid { columns: 7, rows: 5 }, (32, 24)),
        (TileGrid { columns: 32, rows: 24 }, (2040, 1530)),
        (TileGrid { columns: 13, rows: 11 }, (100, 77)),
    ];
    for (grid, (width, height)) in cases {
        let extent = PixelSize::new(width, height);
        let zone_range = |index: u32, zones: u32, size: u32| {
            let start = (u64::from(index) * u64::from(size)).div_ceil(u64::from(zones));
            let end = (u64::from(index + 1) * u64::from(size)).div_ceil(u64::from(zones));
            (start as u32, end as u32)
        };
        for tile_row in 0..grid.rows {
            let (y0, y1) = zone_range(tile_row, grid.rows, height);
            for tile_column in 0..grid.columns {
                let (x0, x1) = zone_range(tile_column, grid.columns, width);
                for (cell_x, cell_y) in [(x0, y0), (x1 - 1, y1 - 1), (x0, y1 - 1), (x1 - 1, y0)] {
                    assert_eq!(
                        tile_of_cell(cell_x, cell_y, extent, grid),
                        (tile_column, tile_row),
                        "сетка {grid:?} на {width}×{height}: угол зоны ({tile_column},{tile_row}) попал в чужую плитку"
                    );
                }
                // Соседние ячейки за границей зоны — в соседней плитке.
                if x1 < width {
                    assert_ne!(tile_of_cell(x1, y0, extent, grid).0, tile_column);
                }
                if y1 < height {
                    assert_ne!(tile_of_cell(x0, y1, extent, grid).1, tile_row);
                }
            }
        }
    }
}

#[test]
fn a_disabled_layer_writes_no_tiles_and_a_grid_beyond_the_journal_limit_is_reported_once() {
    // Слой выключен: ни записи, ни события, ни выделения.
    let off = JournalProbe::recording_with_layers("ae-tiles-off", layers(JournalLayer::White), 8);
    let mut journal = RenderJournal::new(off.sink());
    journal.emit_ae_tiles(
        identity(1),
        0,
        PixelSize::new(32, 24),
        &statistics_of(TileGrid { columns: 4, rows: 4 }),
    );
    let file = off.finish();
    assert!(file.of_kind("shader_summary").is_empty());
    assert!(file.events("shader_summary_unavailable").is_empty());

    // Сетка автоматики шире предела записи журнала (32): запись не собрать, сбой назван один раз за взвод.
    let probe = JournalProbe::recording_with_layers("ae-tiles-wide", layers(JournalLayer::Exposure), 8);
    let mut journal = RenderJournal::new(probe.sink());
    let wide = TileGrid { columns: 33, rows: 2 };
    for sequence in 0..3 {
        journal.emit_ae_tiles(identity(sequence), 0, PixelSize::new(66, 4), &statistics_of(wide));
    }
    let file = probe.finish();
    assert!(file.of_kind("shader_summary").is_empty());
    let events = file.events("shader_summary_unavailable");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["stage"], "ae_tiles");
    assert_eq!(events[0]["reason"], "unsupported_config");
}

// ---- ae_frame ----

fn facts() -> AeFrameFacts {
    AeFrameFacts {
        authority: ExposureAuthority::SemiAutomatic,
        tracking: ExposureTrackingPause::Paused,
        metering: PointOfInterest::Point {
            region: MeteringRegion::new(SensorPoint::new(0.25, 0.5).unwrap(), 0.2).unwrap(),
            request: PointRequestId(12),
        },
        lock: AeAfLock::Locked,
        bias_ev: -1.5,
        target_log2_seconds_iso: Some(-3.25),
        convergence: Some(ProposalConvergence::Holding),
        quality: Some(MeasurementQuality::ClippedHighlights),
        display_gain_ev: Some(0.5),
        directive_generation: Some(7),
        proposal_published: None,
        buffer_size: Some(PixelSize::new(400, 200)),
    }
}

fn decision(verdict: StatisticsVerdict, period: u32) -> StatisticsDecision {
    StatisticsDecision {
        gpu: StatisticsPlan::Compute,
        verdict,
        period: NonZeroU32::new(period).unwrap(),
    }
}

#[test]
fn ae_frame_carries_the_schedule_verdict_the_directive_and_the_target_of_this_frame() {
    let probe = JournalProbe::recording_with_layers("ae-frame", layers(JournalLayer::Exposure), 8);
    let journal = RenderJournal::new(probe.sink());
    journal.note_ae_frame(
        identity(4),
        decision(StatisticsVerdict::Computed(StatisticsReason::Preflash), 6),
        facts,
    );
    journal.note_ae_frame(identity(5), decision(StatisticsVerdict::SkippedByPeriod, 6), || {
        AeFrameFacts {
            proposal_published: None,
            ..facts()
        }
    });
    let file = probe.finish();
    let frames = file.of_kind("ae_frame");
    assert_eq!(frames.len(), 2);
    let first = frames[0];
    assert_eq!(
        (first["seq"].as_u64(), first["sensor_ns"].as_i64()),
        (Some(4), Some(5_004))
    );
    assert_eq!(first["stats"]["period"], 6);
    assert_eq!(first["stats"]["verdict"], "computed");
    assert_eq!(first["stats"]["reason"], "preflash");
    assert_eq!(first["authority"], "semi_automatic");
    assert_eq!(first["tracking"], "paused");
    assert_eq!(first["lock"], "locked");
    assert_eq!(first["bias_ev"], -1.5);
    assert_eq!(first["target_log2_s_iso"], -3.25);
    assert_eq!(first["convergence"], "holding");
    assert_eq!(first["quality"], "clipped_highlights");
    assert_eq!(first["display_gain_ev"], 0.5);
    assert_eq!(first["directive_generation"], 7);
    assert!(first.get("proposal").is_none(), "предложения на кадре не было");
    assert_eq!(first["area"]["kind"], "point");
    assert_eq!(first["area"]["request"], 12);
    assert_eq!(frames[1]["stats"]["verdict"], "skipped_by_period");
    assert!(frames[1]["stats"].get("reason").is_none());
}

#[test]
fn the_point_rect_keeps_the_tap_as_its_center_is_square_in_pixels_and_is_clipped_by_the_frame() {
    // Кадр 400×200: сторона квадрата — 20 % меньшей стороны (200) = 40 пкс = 0,1 по ширине и 0,2 по высоте.
    let region = MeteringRegion::new(SensorPoint::new(0.5, 0.5).unwrap(), 0.2).unwrap();
    let [x, y, width, height] = region_rect(region, Some(PixelSize::new(400, 200)));
    assert!((x - 0.45).abs() < 1e-6 && (y - 0.4).abs() < 1e-6, "{x} {y}");
    assert!(
        (width - 0.1).abs() < 1e-6 && (height - 0.2).abs() < 1e-6,
        "{width} {height}"
    );
    // Тап у края: прямоугольник обрезан по кадру, а не вылезает за него.
    let edge = MeteringRegion::new(SensorPoint::new(0.0, 1.0).unwrap(), 0.2).unwrap();
    let [x, y, width, height] = region_rect(edge, Some(PixelSize::new(400, 200)));
    assert_eq!((x, y), (0.0, 0.9));
    assert!(
        (width - 0.05).abs() < 1e-6 && (height - 0.1).abs() < 1e-6,
        "{width} {height}"
    );
    // Размер кадра неизвестен — кадр считается квадратным.
    let [_, _, square_width, square_height] = region_rect(region, None);
    assert!((square_width - 0.2).abs() < 1e-6 && (square_height - 0.2).abs() < 1e-6);
}

#[test]
fn the_point_rect_formula_gives_the_same_numbers_as_the_engine_action_records_for_the_same_tap() {
    // Числа из тестов `metering_point` движка камеры (`camera-core`, `engine/journal/actions.rs`): одна копия формулы
    // обязана давать те же прямоугольники, иначе `ae_frame.area.rect` и `metering_point.rect` одного тапа разойдутся.
    let region = |x, y, fraction| MeteringRegion::new(SensorPoint::new(x, y).unwrap(), fraction).unwrap();
    let [left, top, width, height] = region_rect(region(0.5, 0.5, 0.3), Some(PixelSize::new(4000, 3000)));
    assert!((left + width / 2.0 - 0.5).abs() < 1e-6 && (top + height / 2.0 - 0.5).abs() < 1e-6);
    assert!((width * 4000.0 - 900.0).abs() < 0.5 && (height * 3000.0 - 900.0).abs() < 0.5);
    let [left, top, width, height] = region_rect(region(0.0, 1.0, 0.4), None);
    assert_eq!((left, top), (0.0, 0.8));
    assert!((width - 0.2).abs() < 1e-6 && (height - 0.2).abs() < 1e-6);
}

// ---- white_frame ----

fn white_facts(applied: Option<WhitePoint>) -> WhiteFrameFacts {
    WhiteFrameFacts {
        applied,
        target: Some(WhitePoint {
            mired: 200.0,
            duv: 0.005,
        }),
        ramp_progress: Some(0.25),
        directive_generation: Some(3),
        request: Some(41),
        cold_start: Some(ColdStartNote::ShowForced { hidden: 6 }),
    }
}

#[test]
fn white_frame_writes_the_xy_that_went_to_the_isp_and_tells_when_no_directive_was_applied() {
    let probe = JournalProbe::recording_with_layers("white-frame", layers(JournalLayer::White), 8);
    let journal = RenderJournal::new(probe.sink());
    let sent_to_isp = Chromaticity { x: 0.3127, y: 0.329 };
    journal.note_white_frame(identity(1), sent_to_isp, || {
        white_facts(Some(WhitePoint {
            mired: 180.0,
            duv: 0.002,
        }))
    });
    journal.note_white_frame(identity(2), Chromaticity::D65, || WhiteFrameFacts {
        ramp_progress: None,
        cold_start: None,
        ..white_facts(None)
    });
    let file = probe.finish();
    let frames = file.of_kind("white_frame");
    assert_eq!(frames.len(), 2);
    let first = frames[0];
    assert_eq!(first["applied_xy"]["x"], 0.3127);
    assert_eq!(first["applied_xy"]["y"], 0.329);
    assert_eq!(first["applied_from"], "directive");
    assert_eq!(first["applied"]["mired"], 180.0);
    assert_eq!(first["target"]["duv"], 0.005);
    assert_eq!(first["transition"]["state"], "ramping");
    assert_eq!(first["transition"]["progress"], 0.25);
    assert_eq!(first["directive_generation"], 3);
    assert_eq!(first["request"], 41);
    assert_eq!(first["cold_start"]["state"], "show_forced");
    assert_eq!(first["cold_start"]["hidden"], 6);
    let second = frames[1];
    assert_eq!(second["applied_from"], "no_directive");
    assert!(second.get("applied").is_none(), "у запасного белого нет майредов");
    assert_eq!(second["transition"]["state"], "none");
    assert!(second.get("cold_start").is_none());
}

#[test]
fn a_disabled_layer_never_reads_the_facts() {
    let probe = JournalProbe::recording_with_layers("lazy", layers(JournalLayer::Exposure), 8);
    let journal = RenderJournal::new(probe.sink());
    journal.note_white_frame(identity(1), Chromaticity::D65, || {
        panic!("слой `white` выключен: факты не читаются")
    });
    let disabled = RenderJournal::default();
    disabled.note_ae_frame(identity(1), decision(StatisticsVerdict::NotNeeded, 4), || {
        panic!("журнал выключен: факты не читаются")
    });
    let file = probe.finish();
    assert!(file.of_kind("white_frame").is_empty());
}

// ---- ae_metering и действие ----

#[test]
fn the_metering_observer_writes_the_measured_frame_the_verdict_and_the_numbers_and_a_failure_also_makes_an_event() {
    use crate::vulkan_backend::camera::exposure::{MeteredFrame, MeteringNote};
    let probe = JournalProbe::recording_with_layers("ae-metering", layers(JournalLayer::Exposure), 8);
    let journal = RenderJournal::new(probe.sink());
    let mut observer = journal.metering_observer();
    let frame = MeteredFrame {
        sequence: 21,
        sensor_timestamp_nanos: 9_000,
    };
    let measurement = ExposureMeasurement {
        required_product: camera_contract::auto_exposure::ExposureProduct::from_seconds_iso(0.5).unwrap(),
        quality: MeasurementQuality::TooDark,
        scene_log2_luminance: -4.0,
        clipped_fraction: 0.125,
        dark_fraction: 0.5,
        used_weight: 0.75,
        protection_ev: -0.25,
        mean_luminance: 0.1,
        mean_green_level: 0.2,
    };
    observer.note_metering(MeteringNote {
        frame,
        area: MeteredArea::Point(PointRequestId(5)),
        verdict: MeteringVerdict::Accepted,
        measurement: Some(measurement),
        failure: None,
    });
    observer.note_metering(MeteringNote {
        frame,
        area: MeteredArea::WholeFrame,
        verdict: MeteringVerdict::Failed,
        measurement: None,
        failure: Some(MeasurementFailure::NoUsableTiles),
    });
    let file = probe.finish();
    let records = file.of_kind("ae_metering");
    assert_eq!(records.len(), 2);
    let accepted = records[0];
    assert_eq!(
        (accepted["seq"].as_u64(), accepted["sensor_ns"].as_i64()),
        (Some(21), Some(9_000))
    );
    assert_eq!(accepted["verdict"], "accepted");
    assert_eq!(accepted["area"]["request"], 5);
    assert_eq!(accepted["measurement"]["required_log2_s_iso"], -1.0);
    assert_eq!(accepted["measurement"]["quality"], "too_dark");
    assert_eq!(accepted["measurement"]["scene_log2_luminance"], -4.0);
    assert_eq!(accepted["measurement"]["used_weight"], 0.75);
    assert_eq!(records[1]["verdict"], "failed");
    assert!(records[1].get("measurement").is_none());
    let failures = file.events("ae_measurement_failed");
    assert_eq!(failures.len(), 1, "отказ — ещё и событие основы");
    assert_eq!(
        (failures[0]["seq"].as_u64(), failures[0]["reason"].as_str()),
        (Some(21), Some("no_usable_tiles"))
    );
}

#[test]
fn the_metering_failure_event_is_written_even_when_the_exposure_layer_is_off() {
    use crate::vulkan_backend::camera::exposure::{MeteredFrame, MeteringNote};
    let probe = JournalProbe::recording("ae-metering-base");
    let journal = RenderJournal::new(probe.sink());
    journal.metering_observer().note_metering(MeteringNote {
        frame: MeteredFrame {
            sequence: 1,
            sensor_timestamp_nanos: 1,
        },
        area: MeteredArea::WholeFrame,
        verdict: MeteringVerdict::Failed,
        measurement: None,
        failure: Some(MeasurementFailure::GridMismatch),
    });
    let file = probe.finish();
    assert!(file.of_kind("ae_metering").is_empty(), "слой выключен");
    assert_eq!(
        file.events("ae_measurement_failed").len(),
        1,
        "сбой основы пишется всегда (E12)"
    );
}

#[test]
fn the_metering_period_action_names_the_frames_between_measurements() {
    let probe = JournalProbe::recording("metering-period");
    let journal = RenderJournal::new(probe.sink());
    journal.note_metering_period_applied(NonZeroU32::new(9).unwrap());
    let file = probe.finish();
    let actions = file.actions("metering_period");
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["frames"], 9);
}
