#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Сводки шейдера (сессия 01a): слой, сетка зон, полоса сводок, предыстория и итог — через публичный API.

mod common;

use std::cell::Cell;
use std::time::Duration;

use common::{
    SUMMARY_FIELDS, TempDir, begin, camera_frame, enable, enable_processing_zoom, end, fast_config, read_lines,
    service_in, summary_record, summary_word,
};
use frame_journal::{
    JournalConfig, JournalDesired, JournalLayer, JournalSummaryGrid, LayerSet, SummaryGridSide, SummaryShapeError,
};
use serde_json::{Value, json};

fn square(side: u32) -> JournalSummaryGrid {
    JournalSummaryGrid::square(SummaryGridSide::new(side).unwrap())
}

fn summary_lines(lines: &[Value]) -> Vec<&Value> {
    lines.iter().filter(|line| line["k"] == "shader_summary").collect()
}

fn lost_in_lane(lines: &[Value], lane: &str) -> u64 {
    lines
        .iter()
        .filter(|line| line["event"] == "journal_records_lost" && line["lane"] == lane)
        .map(|line| line["count"].as_u64().unwrap())
        .sum()
}

/// Слой выключен: сводок в файле нет, `make` не вызывался ни разу, основа пишется как обычно.
#[test]
fn layer_off_writes_no_summaries_and_never_calls_make() {
    let temp = TempDir::new("summary-off");
    let service = service_in(temp.path(), fast_config());
    enable(&service); // слоёв нет
    let sink = service.sink();
    let path = begin(&service, "off.mov");

    let make_calls = Cell::new(0);
    for seq in 0..5 {
        sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
            make_calls.set(make_calls.get() + 1);
            summary_record(seq, sink.summary_grid())
        });
        sink.emit_base(|| camera_frame(seq));
    }
    end(&service);

    assert_eq!(make_calls.get(), 0, "выключенный слой не собирает сводку");
    let lines = read_lines(&path);
    assert!(summary_lines(&lines).is_empty());
    assert_eq!(lines.iter().filter(|line| line["k"] == "camera_frame").count(), 5);
    let footer = lines.last().unwrap();
    assert!(footer["counts"].get("shader_summary").is_none(), "{footer}");
    assert_eq!(footer["counts"]["camera_frame"], 5);
}

/// Журнал целиком выключен: сводка не собирается и без слоя в наборе, и с ним.
#[test]
fn journal_off_never_calls_make_even_with_the_layer_requested() {
    let temp = TempDir::new("summary-journal-off");
    let service = service_in(temp.path(), fast_config());
    service.set_desired(JournalDesired::disabled());
    let sink = service.sink();
    let make_calls = Cell::new(0);
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
        make_calls.set(make_calls.get() + 1);
        summary_record(1, sink.summary_grid())
    });
    assert_eq!(make_calls.get(), 0);
    assert!(!sink.is_layer_active(JournalLayer::ProcessingZoom));
}

/// Слой включён: в файле точные числа по полям и зонам, у каждой строки свой кадр, итог их считает.
#[test]
fn layer_on_writes_exact_numbers_and_the_footer_counts_them() {
    let temp = TempDir::new("summary-on");
    let service = service_in(temp.path(), fast_config());
    enable_processing_zoom(&service, square(2));
    let sink = service.sink();
    assert!(sink.is_layer_active(JournalLayer::ProcessingZoom));
    let path = begin(&service, "on.mov");

    for seq in [7, 8, 9] {
        sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
            summary_record(seq, sink.summary_grid())
        });
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!(["processing_zoom"]));
    let summaries = summary_lines(&lines);
    assert_eq!(summaries.len(), 3);
    for (line, seq) in summaries.iter().zip([7u64, 8, 9]) {
        assert_eq!(line["seq"], seq);
        assert_eq!(line["sensor_ns"], 1_000 * seq);
        assert_eq!(line["slot"], seq % 3);
        assert_eq!(line["stage"], "video_tail");
        assert_eq!(line["variant"], "ha_dual_lut");
        assert_eq!(line["unit"], "px");
        assert_eq!(line["grid"], json!([2, 2]));
        assert_eq!(line["extent"], json!([1920, 1080]));
        assert_eq!(line["group"], json!([64, 8]));
        // Поле целиком — один массив по зонам; число называет и кадр, и зону, и поле.
        let expected_zones: Vec<Vec<u32>> = (0..SUMMARY_FIELDS.len())
            .map(|field| (0..4).map(|zone| summary_word(seq, zone, field)).collect())
            .collect();
        assert_eq!(line["zones"]["clipped_px"], json!(expected_zones[0]));
        assert_eq!(line["zones"]["luma_q1023_sum"], json!(expected_zones[1]));
    }
    // Точные числа первого кадра, записанные руками: кадр 7, зоны 0..3, поле 0 — чётные слова.
    assert_eq!(summaries[0]["zones"]["clipped_px"], json!([7000, 7002, 7004, 7006]));
    assert_eq!(summaries[0]["zones"]["luma_q1023_sum"], json!([7001, 7003, 7005, 7007]));
    assert_eq!(lines.last().unwrap()["counts"]["shader_summary"], 3);
    assert_eq!(
        summary.records_written,
        lines.len() as u64 - 2,
        "все строки, кроме заголовка и итога"
    );
    assert_eq!(summary.records_lost, 0);
}

/// Сетка применяется на старте записи, замораживается на её время и действует со следующей записи.
#[test]
fn grid_is_applied_at_begin_and_frozen_during_the_recording() {
    let temp = TempDir::new("summary-grid");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();
    assert_eq!(sink.summary_grid(), JournalSummaryGrid::DEFAULT, "до включения — 4×4");

    enable_processing_zoom(&service, square(8));
    assert_eq!(sink.summary_grid(), square(8), "вне записи желание действует сразу");
    let first = begin(&service, "grid-first.mov");

    enable_processing_zoom(&service, square(16));
    assert_eq!(sink.summary_grid(), square(8), "посреди записи сетка не меняется");
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || summary_record(1, sink.summary_grid()));
    end(&service);
    assert_eq!(
        sink.summary_grid(),
        square(16),
        "после конца записи желание вступило в силу"
    );

    let second = begin(&service, "grid-second.mov");
    end(&service);

    let first_lines = read_lines(&first);
    assert_eq!(first_lines[0]["summary_grid"], json!({"columns": 8, "rows": 8}));
    assert_eq!(summary_lines(&first_lines)[0]["grid"], json!([8, 8]));
    assert_eq!(
        read_lines(&second)[0]["summary_grid"],
        json!({"columns": 16, "rows": 16}),
        "следующая запись несёт новую сетку"
    );
}

/// Предел конфига урезает сетку: служба не применит сетку крупнее `summary_grid_max_side`.
#[test]
fn grid_is_clipped_to_the_configured_maximum() {
    let temp = TempDir::new("summary-grid-clip");
    let config = JournalConfig {
        summary_grid_max_side: 8,
        ..fast_config()
    };
    let service = service_in(temp.path(), config);
    enable_processing_zoom(&service, square(16));
    let sink = service.sink();
    assert_eq!(sink.summary_grid(), square(8));
    let path = begin(&service, "clip.mov");
    end(&service);
    let header = &read_lines(&path)[0];
    assert_eq!(header["summary_grid"], json!({"columns": 8, "rows": 8}));
    assert_eq!(header["config"]["summary_grid_max_side"], 8);
    assert_eq!(header["config"]["summary_queue_capacity"], 128);
}

/// Заголовок без слоя тоже называет сетку (по умолчанию 4×4).
#[test]
fn header_names_the_default_grid_when_no_layer_is_on() {
    let temp = TempDir::new("summary-grid-default");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let path = begin(&service, "default-grid.mov");
    end(&service);
    assert_eq!(read_lines(&path)[0]["summary_grid"], json!({"columns": 4, "rows": 4}));
}

/// Полоса сводок переполнена: потеря посчитана и видна событием с пометкой полосы; основа не пострадала.
#[test]
fn summary_lane_overflow_is_counted_and_reported_and_base_is_unaffected() {
    let temp = TempDir::new("summary-overflow");
    // Полоса на 4 сводки, поток записи просыпается раз в секунду: пока тест отдаёт сводки, полоса не вычерпана.
    let config = JournalConfig {
        summary_queue_capacity: 4,
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable_processing_zoom(&service, JournalSummaryGrid::DEFAULT);
    let sink = service.sink();
    let path = begin(&service, "summary-overflow.mov");

    const EMITTED: u64 = 40;
    for seq in 0..EMITTED {
        sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
            summary_record(seq, sink.summary_grid())
        });
        sink.emit_base(|| camera_frame(seq));
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    let written = summary_lines(&lines).len() as u64;
    let lost = lost_in_lane(&lines, "summary");
    assert!(lost > 0, "полоса на 4 места обязана переполниться");
    assert_eq!(written + lost, EMITTED, "записано + потеряно = отдано");
    assert_eq!(written, 4, "поместились ровно места полосы");
    assert_eq!(
        lines.iter().filter(|line| line["k"] == "camera_frame").count() as u64,
        EMITTED,
        "основная очередь целая: ни одной потери основы"
    );
    assert_eq!(lost_in_lane(&lines, "base"), 0);
    assert!(
        lines
            .iter()
            .filter(|line| line["event"] == "journal_records_lost")
            .all(|line| line["lane"] == "summary"),
        "у потери основной очереди пометки нет, а таких потерь не было"
    );
    assert_eq!(lines.last().unwrap()["records_lost"], lost);
    assert_eq!(summary.records_lost, lost);
}

/// Сводка с неверной формой не пропадает молча: она считается потерянной и видна в итоге.
#[test]
fn malformed_summary_is_counted_as_lost() {
    let temp = TempDir::new("summary-malformed");
    let service = service_in(temp.path(), fast_config());
    enable_processing_zoom(&service, JournalSummaryGrid::DEFAULT);
    let sink = service.sink();
    let path = begin(&service, "malformed.mov");

    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || Err(SummaryShapeError::NoFields));
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || summary_record(3, sink.summary_grid()));
    let summary = end(&service);

    let lines = read_lines(&path);
    assert_eq!(summary_lines(&lines).len(), 1, "годная сводка записана");
    assert_eq!(lost_in_lane(&lines, "summary"), 1);
    assert_eq!(summary.records_lost, 1);
}

/// Сводки, отданные до `begin`, попадают в предысторию вместе с основой.
#[test]
fn prehistory_carries_summaries() {
    let temp = TempDir::new("summary-prehistory");
    let service = service_in(temp.path(), fast_config());
    enable_processing_zoom(&service, square(2));
    let sink = service.sink();

    sink.emit_base(|| camera_frame(1));
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || summary_record(1, sink.summary_grid()));
    std::thread::sleep(Duration::from_millis(60)); // поток записи успел вычерпать обе полосы в предысторию
    let path = begin(&service, "prehistory.mov");
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || summary_record(2, sink.summary_grid()));
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["prehistory_records"], 2);
    assert_eq!(lines[1]["k"], "camera_frame");
    assert_eq!(
        lines[2]["k"], "shader_summary",
        "сводка предыстории идёт сразу за основой"
    );
    assert_eq!(lines[2]["seq"], 1);
    assert_eq!(lines[2]["zones"]["clipped_px"], json!([1000, 1002, 1004, 1006]));
    assert_eq!(summary_lines(&lines).len(), 2);
    assert_eq!(lines.last().unwrap()["counts"]["shader_summary"], 2);
}

/// Две полосы сливаются в файле по времени отдачи: строки не прыгают назад.
#[test]
fn base_and_summary_lines_are_merged_in_time_order() {
    let temp = TempDir::new("summary-order");
    // Один такт на всю запись: обе полосы вычерпываются разом при `end`, и порядок строк решает слияние.
    let config = JournalConfig {
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable_processing_zoom(&service, JournalSummaryGrid::DEFAULT);
    let sink = service.sink();
    let path = begin(&service, "order.mov");

    for seq in 0..4 {
        sink.emit_base(|| camera_frame(seq));
        sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
            summary_record(seq, sink.summary_grid())
        });
    }
    end(&service);

    let lines = read_lines(&path);
    let body = &lines[1..lines.len() - 1];
    let kinds: Vec<&str> = body.iter().map(|line| line["k"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        vec![
            "camera_frame",
            "shader_summary",
            "camera_frame",
            "shader_summary",
            "camera_frame",
            "shader_summary",
            "camera_frame",
            "shader_summary"
        ]
    );
    let stamps: Vec<u64> = body.iter().map(|line| line["t"].as_u64().unwrap()).collect();
    assert!(stamps.windows(2).all(|pair| pair[0] <= pair[1]), "{stamps:?}");
}

/// Слой «Обработка и зум» включается по имени из конфига запуска (набор слоёв строится из имён).
#[test]
fn layer_is_selectable_by_its_name() {
    assert_eq!(
        LayerSet::from_names(["processing_zoom"]).unwrap(),
        LayerSet::empty().with(JournalLayer::ProcessingZoom)
    );
    assert_eq!(
        LayerSet::from_names(["speed_encoder"]).unwrap(),
        LayerSet::empty().with(JournalLayer::SpeedEncoder)
    );
    assert_eq!(
        LayerSet::from_names(["stabilization"]).unwrap(),
        LayerSet::empty().with(JournalLayer::Stabilization)
    );
    assert_eq!(
        LayerSet::from_names(["denoise"]).unwrap(),
        LayerSet::empty().with(JournalLayer::Denoise)
    );
    assert_eq!(
        LayerSet::from_names(["exposure"]).unwrap(),
        LayerSet::empty().with(JournalLayer::Exposure)
    );
    assert_eq!(
        LayerSet::from_names(["white"]).unwrap(),
        LayerSet::empty().with(JournalLayer::White)
    );
    assert_eq!(
        LayerSet::from_names(["focus"]).unwrap(),
        LayerSet::empty().with(JournalLayer::Focus)
    );
    assert_eq!(
        JournalLayer::PRODUCT,
        &[
            JournalLayer::ProcessingZoom,
            JournalLayer::SpeedEncoder,
            JournalLayer::Stabilization,
            JournalLayer::Denoise,
            JournalLayer::Exposure,
            JournalLayer::White,
            JournalLayer::Focus
        ]
    );
}
