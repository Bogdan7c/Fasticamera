#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Слои `denoise` и `processing_zoom` через настоящую службу журнала: приёмник, полоса `processing`, файл, заголовок,
//! итог, предыстория и слияние полос по времени. Только публичный API crate-а.

mod common;

use std::cell::Cell;
use std::time::Duration;

use common::processing as sample;
use common::{TempDir, begin, camera_frame, end, fast_config, read_lines, service_in, summary_record};
use frame_journal::record::{
    BaseRecord, DenoiseRecord, DenoiseRestartReason, EventRecord, ProcessingRecordError, ProcessingZoomRecord,
};
use frame_journal::{
    JournalConfig, JournalDesired, JournalLayer, JournalService, JournalSink, JournalSummaryGrid, LayerSet,
    SummaryGridSide,
};
use serde_json::{Value, json};

fn layers(denoise: bool, zoom: bool) -> LayerSet {
    let mut set = LayerSet::empty();
    if denoise {
        set = set.with(JournalLayer::Denoise);
    }
    if zoom {
        set = set.with(JournalLayer::ProcessingZoom);
    }
    set
}

fn enable_layers(service: &JournalService, denoise: bool, zoom: bool) {
    service.set_desired(JournalDesired::enabled(layers(denoise, zoom)));
}

fn denoise_frame(seq: u64) -> Result<DenoiseRecord, ProcessingRecordError> {
    Ok(DenoiseRecord::DenoiseFrame(sample::folded_frame(seq)))
}

fn zoom_plan(seq: u64) -> Result<ProcessingZoomRecord, ProcessingRecordError> {
    Ok(ProcessingZoomRecord::ZoomPlan(sample::zoom_plan(seq)))
}

fn lines_of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["k"] == kind).collect()
}

/// Сколько записей потеряно на полосе `lane` по событиям `journal_records_lost` (основная — без `lane`).
fn lost_on(lines: &[Value], lane: &str) -> u64 {
    lines
        .iter()
        .filter(|line| line["event"] == "journal_records_lost")
        .filter(|line| line["lane"].as_str().unwrap_or("base") == lane)
        .map(|line| line["count"].as_u64().unwrap())
        .sum()
}

fn footer_of(lines: &[Value]) -> &Value {
    let footer = lines.last().unwrap();
    assert_eq!(footer["k"], "footer");
    footer
}

/// Строка файла без метки `t` и сквозного номера `n`.
fn without_stamp(line: &Value) -> Value {
    let mut body = line.clone();
    let fields = body.as_object_mut().unwrap();
    fields.remove("t").unwrap();
    fields.remove("n").unwrap();
    body
}

#[test]
fn both_layers_off_build_nothing_and_write_nothing_but_base() {
    let temp = TempDir::new("processing-off");
    let service = service_in(temp.path(), fast_config());
    enable_layers(&service, false, false);
    let sink = service.sink();
    let path = begin(&service, "off.mov");

    let make_calls = Cell::new(0);
    sink.emit_denoise(|| {
        make_calls.set(make_calls.get() + 1);
        denoise_frame(1)
    });
    sink.emit_processing_zoom(|| {
        make_calls.set(make_calls.get() + 1);
        zoom_plan(1)
    });
    sink.emit_base(|| camera_frame(1));
    let summary = end(&service);

    assert_eq!(make_calls.get(), 0, "выключенные слои не вызывают make");
    assert!(!sink.is_layer_active(JournalLayer::Denoise));
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!([]));
    for kind in ["denoise_frame", "zoom_plan"] {
        assert!(lines_of_kind(&lines, kind).is_empty(), "{kind}");
        assert!(footer_of(&lines)["counts"].get(kind).is_none(), "{kind}");
    }
    assert_eq!(lines_of_kind(&lines, "camera_frame").len(), 1, "основа пишется");
    assert_eq!(summary.records_lost, 0);
}

/// Каждый метод стоит на воротах СВОЕГО слоя: включённый соседний слой не открывает чужие ворота.
#[test]
fn each_emit_method_is_gated_by_its_own_layer_only() {
    let temp = TempDir::new("processing-gates");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();

    // Только `denoise`: запись зума не собирается, запись шумодава — пишется.
    enable_layers(&service, true, false);
    let path = begin(&service, "denoise-only.mov");
    let zoom_calls = Cell::new(0);
    sink.emit_processing_zoom(|| {
        zoom_calls.set(zoom_calls.get() + 1);
        zoom_plan(1)
    });
    sink.emit_denoise(|| denoise_frame(1));
    end(&service);
    assert_eq!(zoom_calls.get(), 0);
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!(["denoise"]));
    assert_eq!(lines_of_kind(&lines, "denoise_frame").len(), 1);
    assert!(lines_of_kind(&lines, "zoom_plan").is_empty());

    // Только `processing_zoom`: наоборот.
    enable_layers(&service, false, true);
    let path = begin(&service, "zoom-only.mov");
    let denoise_calls = Cell::new(0);
    sink.emit_denoise(|| {
        denoise_calls.set(denoise_calls.get() + 1);
        denoise_frame(2)
    });
    sink.emit_processing_zoom(|| zoom_plan(2));
    end(&service);
    assert_eq!(denoise_calls.get(), 0);
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!(["processing_zoom"]));
    assert_eq!(lines_of_kind(&lines, "zoom_plan").len(), 1);
    assert!(lines_of_kind(&lines, "denoise_frame").is_empty());
}

#[test]
fn a_disconnected_sink_and_a_switched_off_journal_never_call_make() {
    let make_calls = Cell::new(0);
    let disabled = JournalSink::disabled();
    disabled.emit_denoise(|| {
        make_calls.set(make_calls.get() + 1);
        denoise_frame(1)
    });
    disabled.emit_processing_zoom(|| {
        make_calls.set(make_calls.get() + 1);
        zoom_plan(1)
    });

    let temp = TempDir::new("processing-journal-off");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();
    enable_layers(&service, true, true);
    assert!(sink.is_layer_active(JournalLayer::Denoise));
    service.set_desired(JournalDesired::disabled());
    sink.emit_denoise(|| {
        make_calls.set(make_calls.get() + 1);
        denoise_frame(2)
    });
    sink.emit_processing_zoom(|| {
        make_calls.set(make_calls.get() + 1);
        zoom_plan(2)
    });
    assert_eq!(make_calls.get(), 0);
}

#[test]
fn every_kind_reaches_the_file_in_emission_order_with_exact_text_and_footer_counts() {
    let temp = TempDir::new("processing-all-kinds");
    let service = service_in(temp.path(), fast_config());
    enable_layers(&service, true, true);
    let sink = service.sink();
    let path = begin(&service, "kinds.mov");

    let denoise_records = [
        DenoiseRecord::DenoiseFrame(sample::folded_frame(5)),
        DenoiseRecord::DenoiseAlign(sample::align(5, 24)),
        DenoiseRecord::DenoiseFrame(sample::restarted_frame(6)),
    ];
    let zoom_records = [
        ProcessingZoomRecord::ProcessingParams(sample::params(5)),
        ProcessingZoomRecord::ZoomPlan(sample::zoom_plan(5)),
        ProcessingZoomRecord::ZoomPlanChanged(sample::zoom_plan_changed(5)),
        ProcessingZoomRecord::StreamChange(sample::stream_change_new_passport()),
    ];
    // Чередуем слои: порядок отдачи один на полосу, значит, и порядок в файле тот же.
    // Метки времени строго растут: между отдачами пауза, чтобы слияние полос не зависело от равных меток.
    let mut expected_text = Vec::new();
    for index in 0..denoise_records.len().max(zoom_records.len()) {
        if let Some(record) = denoise_records.get(index) {
            sink.emit_denoise(|| Ok(*record));
            expected_text.push(serde_json::to_string(record).unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
        if let Some(record) = zoom_records.get(index) {
            sink.emit_processing_zoom(|| Ok(*record));
            expected_text.push(serde_json::to_string(record).unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let summary = end(&service);

    let text = std::fs::read_to_string(&path).unwrap();
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!(["processing_zoom", "denoise"]));
    assert_eq!(lines[0]["config"]["processing_queue_capacity"], 256);
    // Точный текст каждой строки: метка `t`, сквозной номер `n`, затем ровно то, что отдал продюсер.
    let written: Vec<String> = text
        .lines()
        .filter(|line| line.starts_with("{\"t\":"))
        .filter(|line| !(line.contains("\"k\":\"footer\"") || line.contains("\"k\":\"header\"")))
        .map(|line| format!("{{{}", line.splitn(3, ',').nth(2).unwrap()))
        .collect();
    assert_eq!(
        written, expected_text,
        "записи слоёв в файле — в порядке отдачи, строка в строку"
    );

    let counts = &footer_of(&lines)["counts"];
    assert_eq!(counts["denoise_frame"], 2);
    assert_eq!(counts["denoise_align"], 1);
    for kind in ["processing_params", "zoom_plan", "zoom_plan_changed", "stream_change"] {
        assert_eq!(counts[kind], 1, "итог считает вид `{kind}`");
    }
    assert_eq!(summary.records_lost, 0);
    assert_eq!(
        summary.records_written,
        lines.len() as u64 - 2,
        "все строки, кроме заголовка и итога"
    );
    // Полный набор из 24 плиток дошёл до файла целиком.
    let align = lines_of_kind(&lines, "denoise_align")[0];
    assert_eq!(align["tiles"].as_array().unwrap().len(), 24);
}

/// Запись полосы встаёт в файл между записями основы по времени отдачи (слияние полос), а базовые события шумодава
/// пишутся и без слоя.
#[test]
fn lane_records_interleave_with_base_by_time_and_base_denoise_events_need_no_layer() {
    let temp = TempDir::new("processing-merge");
    let service = service_in(temp.path(), fast_config());
    enable_layers(&service, true, false);
    let sink = service.sink();
    let path = begin(&service, "merge.mov");

    let pause = || std::thread::sleep(Duration::from_millis(2));
    sink.emit_base(|| camera_frame(1));
    pause();
    sink.emit_denoise(|| denoise_frame(1));
    pause();
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::DenoiseReset {
            seq: 1,
            sensor_ns: 1000,
            reason: DenoiseRestartReason::FirstFrame,
            cause: None,
        })
    });
    pause();
    sink.emit_denoise(|| Ok(DenoiseRecord::DenoiseAlign(sample::align(1, 0))));
    pause();
    sink.emit_base(|| camera_frame(2));
    let summary = end(&service);

    let lines = read_lines(&path);
    let order: Vec<String> = lines[1..lines.len() - 1]
        .iter()
        .map(|line| match line["event"].as_str() {
            Some(event) => format!("event:{event}"),
            None => line["k"].as_str().unwrap().to_owned(),
        })
        .collect();
    assert_eq!(
        order,
        [
            "camera_frame",
            "denoise_frame",
            "event:denoise_reset",
            "denoise_align",
            "camera_frame"
        ]
    );
    assert_eq!(footer_of(&lines)["events"]["denoise_reset"], 1);
    assert_eq!(summary.records_lost, 0);
}

/// Слой выключен, а событие шумодава в основе всё равно пишется (FR4: сбой виден при любом наборе слоёв).
#[test]
fn denoise_base_events_are_written_with_no_layer_enabled() {
    let temp = TempDir::new("processing-events-no-layer");
    let service = service_in(temp.path(), fast_config());
    enable_layers(&service, false, false);
    let sink = service.sink();
    let path = begin(&service, "events.mov");

    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::DenoiseGpuReset {
            seq: 4,
            sensor_ns: 4000,
            usable_tiles: 2,
            inlier_tiles: 0,
            required_inliers: 6,
        })
    });
    end(&service);

    let lines = read_lines(&path);
    let events: Vec<Value> = lines
        .iter()
        .filter(|line| line["event"] == "denoise_gpu_reset")
        .map(without_stamp)
        .collect();
    assert_eq!(
        events,
        vec![json!({
            "k": "event", "event": "denoise_gpu_reset", "seq": 4, "sensor_ns": 4000,
            "usable_tiles": 2, "inlier_tiles": 0, "required_inliers": 6
        })]
    );
}

/// Полоса `processing` переполнена: потеря посчитана и видна событием с пометкой полосы; остальные полосы целы.
#[test]
fn lane_overflow_is_counted_reported_with_the_processing_lane_and_other_lanes_are_unaffected() {
    let temp = TempDir::new("processing-overflow");
    // Полоса на 4 записи, поток записи просыпается раз в секунду: пока тест отдаёт записи, полоса не вычерпана.
    let config = JournalConfig {
        processing_queue_capacity: 4,
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable_layers(&service, true, true);
    let sink = service.sink();
    let path = begin(&service, "processing-overflow.mov");

    const EMITTED: u64 = 40;
    for seq in 0..EMITTED {
        sink.emit_denoise(|| denoise_frame(seq));
        sink.emit_base(|| camera_frame(seq));
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    let written = lines_of_kind(&lines, "denoise_frame").len() as u64;
    let lost = lost_on(&lines, "processing");
    assert!(lost > 0, "полоса на 4 места обязана переполниться");
    assert_eq!(written + lost, EMITTED, "записано + потеряно = отдано");
    assert_eq!(written, 4, "поместились ровно места полосы");
    assert_eq!(
        lines_of_kind(&lines, "camera_frame").len() as u64,
        EMITTED,
        "основная очередь целая: ни одной потери основы"
    );
    for other in ["base", "summary", "stabilization"] {
        assert_eq!(lost_on(&lines, other), 0, "полоса `{other}` не пострадала");
    }
    assert_eq!(footer_of(&lines)["records_lost"], lost);
    assert_eq!(footer_of(&lines)["counts"]["denoise_frame"], written);
    assert_eq!(summary.records_lost, lost);
    let kept: Vec<u64> = lines_of_kind(&lines, "denoise_frame")
        .iter()
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(kept, vec![0, 1, 2, 3], "уцелели первые записи, порядок сохранён");
}

/// Запись, которую нельзя собрать, не пропадает молча и не мешает соседним.
#[test]
fn a_record_that_cannot_be_built_is_counted_as_lost_on_the_processing_lane() {
    let temp = TempDir::new("processing-malformed");
    let service = service_in(temp.path(), fast_config());
    enable_layers(&service, true, true);
    let sink = service.sink();
    let path = begin(&service, "malformed.mov");

    sink.emit_denoise(|| {
        let too_many: Vec<_> = (0..25).map(sample::tile).collect();
        Err(frame_journal::record::DenoiseAlignTiles::new(&too_many)
            .map(|_| unreachable!())
            .unwrap_err()
            .into())
    });
    sink.emit_processing_zoom(|| {
        frame_journal::record::InlineText::<16>::new("camera-id-that-is-too-long")
            .map(|_| unreachable!())
            .map_err(ProcessingRecordError::from)
    });
    sink.emit_denoise(|| denoise_frame(2));
    sink.emit_processing_zoom(|| zoom_plan(2));
    let summary = end(&service);

    let lines = read_lines(&path);
    assert_eq!(
        lines_of_kind(&lines, "denoise_frame").len(),
        1,
        "годная запись записана"
    );
    assert_eq!(lines_of_kind(&lines, "zoom_plan").len(), 1);
    assert!(lines_of_kind(&lines, "denoise_align").is_empty());
    assert_eq!(lost_on(&lines, "processing"), 2, "обе несобранные записи посчитаны");
    assert_eq!(summary.records_lost, 2);
}

/// Записи слоёв, отданные до `begin`, попадают в предысторию, и каждая — в своём виде.
#[test]
fn prehistory_carries_processing_lane_records_before_the_recording_starts() {
    let temp = TempDir::new("processing-prehistory");
    let service = service_in(temp.path(), fast_config());
    enable_layers(&service, true, true);
    let sink = service.sink();

    sink.emit_base(|| camera_frame(1));
    sink.emit_denoise(|| denoise_frame(1));
    sink.emit_processing_zoom(|| zoom_plan(1));
    std::thread::sleep(Duration::from_millis(60)); // поток записи вычерпал очереди в предысторию
    let path = begin(&service, "processing-pre.mov");
    sink.emit_denoise(|| denoise_frame(2));
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["prehistory_records"], 3, "основа и две записи полосы");
    let mut pre: Vec<&str> = lines[1..4].iter().map(|line| line["k"].as_str().unwrap()).collect();
    pre.sort_unstable();
    assert_eq!(pre, ["camera_frame", "denoise_frame", "zoom_plan"]);
    let seqs: Vec<u64> = lines_of_kind(&lines, "denoise_frame")
        .iter()
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2], "предыстория, затем запись");
    assert_eq!(footer_of(&lines)["counts"]["denoise_frame"], 2);
}

/// Желание включить слой действует со следующей записи: посреди записи набор слоёв не меняется (E14).
#[test]
fn the_denoise_layer_is_frozen_for_the_running_recording() {
    let temp = TempDir::new("processing-frozen");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();
    enable_layers(&service, false, false);
    let first = begin(&service, "first.mov");
    enable_layers(&service, true, false);
    assert!(
        !sink.is_layer_active(JournalLayer::Denoise),
        "посреди записи слой не включился"
    );
    sink.emit_denoise(|| denoise_frame(1));
    end(&service);
    assert!(
        sink.is_layer_active(JournalLayer::Denoise),
        "после конца записи желание вступило в силу"
    );
    let second = begin(&service, "second.mov");
    sink.emit_denoise(|| denoise_frame(2));
    end(&service);

    assert!(lines_of_kind(&read_lines(&first), "denoise_frame").is_empty());
    assert_eq!(lines_of_kind(&read_lines(&second), "denoise_frame").len(), 1);
}

/// FR34: сетка 32×32 принимается по умолчанию, и сводка во всю сетку доходит до файла целиком.
#[test]
fn a_32x32_summary_is_accepted_by_default_limits_and_reaches_the_file_whole() {
    let temp = TempDir::new("summary-32");
    let service = service_in(temp.path(), fast_config());
    let grid = JournalSummaryGrid::square(SummaryGridSide::new(32).unwrap());
    service.set_desired(JournalDesired::enabled(layers(false, true)).with_summary_grid(grid));
    let sink = service.sink();
    assert_eq!(sink.summary_grid(), grid, "умолчания конфига не урезают сетку 32×32");
    let path = begin(&service, "grid32.mov");
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || summary_record(3, grid));
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["summary_grid"], json!({"columns": 32, "rows": 32}));
    let summaries = lines_of_kind(&lines, "shader_summary");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0]["grid"], json!([32, 32]));
    let zone_counts: Vec<usize> = ["clipped_px", "luma_q1023_sum"]
        .iter()
        .map(|field| summaries[0]["zones"][field].as_array().unwrap().len())
        .collect();
    assert_eq!(zone_counts, [1024, 1024], "по числу на каждую из 1024 зон каждого поля");
    // Последняя зона (1023) не потеряна и не перепутана: число видно по кадру, зоне и полю.
    assert_eq!(
        summaries[0]["zones"]["luma_q1023_sum"][1023],
        common::summary_word(3, 1023, 1)
    );
}
