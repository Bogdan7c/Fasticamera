#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Слой `stabilization` через настоящую службу журнала: приёмник, широкая полоса, файл, заголовок, итог,
//! предыстория. Только публичный API crate-а: так видно, что его хватает продюсеру и повтору на ПК.

mod common;

use std::cell::Cell;

use common::stab;
use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, service_in};
use frame_journal::record::{
    BaseRecord, EventRecord, StabGridRecord, StabRecordError, StabilizationCause, StabilizationRecord,
};
use frame_journal::{
    JournalConfig, JournalDesired, JournalLayer, JournalService, JournalSink, LayerSet, WarpGridDetail,
};
use serde_json::{Value, json};

fn stabilization_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::Stabilization)
}

fn enable_stabilization(service: &JournalService, detail: WarpGridDetail) {
    service.set_desired(JournalDesired::enabled(stabilization_layer()).with_warp_grid(detail));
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

/// Строка файла без метки `t` и сквозного номера `n`: то, что продюсер отдал, в виде JSON.
fn without_stamp(line: &Value) -> Value {
    let mut body = line.clone();
    let fields = body.as_object_mut().unwrap();
    fields.remove("t").unwrap();
    fields.remove("n").unwrap();
    body
}

#[test]
fn disabled_layer_never_builds_records_and_writes_nothing() {
    let temp = TempDir::new("stab-off");
    let service = service_in(temp.path(), fast_config());
    service.set_desired(JournalDesired::enabled(LayerSet::empty()).with_warp_grid(WarpGridDetail::Full));
    let sink = service.sink();
    let path = begin(&service, "off.mov");

    let make_calls = Cell::new(0);
    sink.emit_stabilization(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(StabilizationRecord::StabFrame(stab::frame(1)))
    });
    sink.emit_stabilization_config(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(stab::config())
    });
    sink.emit_base(|| camera_frame(1));
    end(&service);

    assert_eq!(make_calls.get(), 0, "выключенный слой не вызывает make");
    assert!(!sink.is_layer_active(JournalLayer::Stabilization));
    assert!(
        !sink.wants_full_warp_grid(),
        "полная сетка без слоя не запрашивается даже при желании «полная»"
    );
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!([]));
    assert_eq!(
        lines[0]["stab_full_grid"], false,
        "заголовок называет действующее значение, а не сырое желание"
    );
    for kind in [
        "stab_config",
        "stab_input",
        "stab_frame",
        "gyro_samples",
        "stab_control",
        "stab_grid",
    ] {
        assert!(lines_of_kind(&lines, kind).is_empty(), "{kind}");
        assert!(footer_of(&lines)["counts"].get(kind).is_none(), "{kind}");
    }
    assert_eq!(lines_of_kind(&lines, "camera_frame").len(), 1, "основа пишется");
}

#[test]
fn a_disconnected_sink_and_a_switched_off_journal_never_call_make() {
    let make_calls = Cell::new(0);
    let disabled = JournalSink::disabled();
    disabled.emit_stabilization(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(StabilizationRecord::StabFrame(stab::frame(1)))
    });
    assert!(!disabled.wants_full_warp_grid());

    let temp = TempDir::new("stab-journal-off");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();
    enable_stabilization(&service, WarpGridDetail::Full);
    assert!(sink.is_layer_active(JournalLayer::Stabilization));
    assert!(sink.wants_full_warp_grid());
    service.set_desired(JournalDesired::disabled());
    sink.emit_stabilization(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(StabilizationRecord::StabFrame(stab::frame(2)))
    });
    assert_eq!(make_calls.get(), 0);
    assert!(!sink.wants_full_warp_grid(), "журнал выключен — сетка не запрашивается");
}

#[test]
fn every_kind_reaches_the_file_exactly_and_is_counted_by_kind() {
    let temp = TempDir::new("stab-all-kinds");
    let service = service_in(temp.path(), fast_config());
    enable_stabilization(&service, WarpGridDetail::Full);
    let sink = service.sink();
    let path = begin(&service, "kinds.mov");

    sink.emit_stabilization_config(|| Ok(stab::config()));
    let records = stab::one_of_each_hot(5);
    for record in &records {
        sink.emit_stabilization(|| Ok(*record));
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    let header = &lines[0];
    assert_eq!(header["layers"], json!(["stabilization"]));
    assert_eq!(header["stab_full_grid"], true);
    assert_eq!(header["config"]["stabilization_queue_capacity"], 256);

    // Точный текст каждой строки: метка `t`, сквозной номер `n`, затем ровно то, что отдал продюсер (сравнение строк, а не чисел
    // `f32`, которые разбор в `Value` расширил бы до `f64`).
    let text = std::fs::read_to_string(&path).unwrap();
    for record in &records {
        let kind = record.kind_name();
        let body = serde_json::to_string(record).unwrap();
        let expected_tail = &body[1..]; // без открывающей скобки: `"k":...`
        let found: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("{\"t\":") && line.contains(&format!("\"k\":\"{kind}\"")))
            .collect();
        assert_eq!(found.len(), 1, "{kind}");
        // После метки `t` и сквозного номера `n` идёт ровно то, что отдал продюсер.
        let after_stamp = found[0].splitn(3, ',').nth(2).unwrap();
        assert_eq!(after_stamp, expected_tail, "{kind}");
    }
    let config_line = lines_of_kind(&lines, "stab_config");
    assert_eq!(config_line.len(), 1);
    assert_eq!(
        config_line[0]["spec"]["grid"],
        json!({"cols": 17, "rows": 17}),
        "spec вложен объектом"
    );
    assert_eq!(config_line[0]["reason"], "created");

    let counts = &footer_of(&lines)["counts"];
    for kind in [
        "stab_config",
        "stab_input",
        "stab_frame",
        "gyro_samples",
        "stab_control",
        "stab_grid",
    ] {
        assert_eq!(counts[kind], 1, "итог считает вид `{kind}`");
    }
    assert_eq!(summary.records_lost, 0);
    assert_eq!(
        summary.records_written,
        lines.len() as u64 - 2,
        "все строки, кроме заголовка и итога"
    );
}

/// Файл читается построчно теми же типами, а метка `t` у `gyro_samples` не затёрта массивом времён.
#[test]
fn file_lines_read_back_with_their_stamps_and_the_gyro_line_has_a_single_t_key() {
    let temp = TempDir::new("stab-read-back");
    let service = service_in(temp.path(), fast_config());
    enable_stabilization(&service, WarpGridDetail::Full);
    let sink = service.sink();
    let path = begin(&service, "readback.mov");
    let records = stab::one_of_each_hot(3);
    for record in &records {
        sink.emit_stabilization(|| Ok(*record));
    }
    end(&service);

    let text = std::fs::read_to_string(&path).unwrap();
    let mut parsed = Vec::new();
    for line in text.lines() {
        if let Ok((stamp, record)) = StabilizationRecord::parse_line(line) {
            assert!(stamp > 0, "метка момента отдачи есть: {line}");
            if matches!(record, StabilizationRecord::GyroSamples(_)) {
                assert_eq!(
                    line.matches("\"t\":").count(),
                    1,
                    "ровно один ключ `t` в строке: {line}"
                );
            }
            parsed.push(record);
        }
    }
    assert_eq!(parsed, records, "порядок вида за видом сохранён, записи равны отданным");
}

#[test]
fn full_grid_is_effective_only_with_the_layer_and_the_flag_and_is_frozen_per_recording() {
    let temp = TempDir::new("stab-full-grid");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();

    // Слой включён, флаг «только сводка»: сетку никто не просит.
    enable_stabilization(&service, WarpGridDetail::SummaryOnly);
    assert!(sink.is_layer_active(JournalLayer::Stabilization));
    assert!(!sink.wants_full_warp_grid());

    // Флаг «полная», слоя нет: тоже нет.
    service.set_desired(JournalDesired::enabled(LayerSet::empty()).with_warp_grid(WarpGridDetail::Full));
    assert!(!sink.wants_full_warp_grid());

    // Слой и флаг: да. Фиксируется на старте записи (E14).
    enable_stabilization(&service, WarpGridDetail::Full);
    assert!(sink.wants_full_warp_grid());
    let first = begin(&service, "grid-on.mov");
    enable_stabilization(&service, WarpGridDetail::SummaryOnly);
    assert!(sink.wants_full_warp_grid(), "посреди записи желание не действует");
    sink.emit_stabilization(|| Ok(StabilizationRecord::StabGrid(stab::grid(1, 2, 2))));
    end(&service);
    assert!(
        !sink.wants_full_warp_grid(),
        "после конца записи желание вступило в силу"
    );
    let second = begin(&service, "grid-off.mov");
    end(&service);

    let first_lines = read_lines(&first);
    assert_eq!(first_lines[0]["stab_full_grid"], true);
    assert_eq!(lines_of_kind(&first_lines, "stab_grid").len(), 1);
    assert_eq!(
        read_lines(&second)[0]["stab_full_grid"],
        false,
        "следующая запись несёт новое желание"
    );
}

#[test]
fn a_full_grid_nobody_asked_for_is_not_written_and_is_not_a_loss() {
    let temp = TempDir::new("stab-grid-unwanted");
    let service = service_in(temp.path(), fast_config());
    enable_stabilization(&service, WarpGridDetail::SummaryOnly);
    let sink = service.sink();
    let path = begin(&service, "no-grid.mov");

    sink.emit_stabilization(|| Ok(StabilizationRecord::StabGrid(stab::grid(1, 2, 2))));
    sink.emit_stabilization(|| Ok(StabilizationRecord::StabFrame(stab::frame(1))));
    let summary = end(&service);

    let lines = read_lines(&path);
    assert!(lines_of_kind(&lines, "stab_grid").is_empty());
    assert_eq!(lines_of_kind(&lines, "stab_frame").len(), 1, "остальное слоя пишется");
    assert_eq!(summary.records_lost, 0, "нежеланная сетка — не потеря");
}

/// Полоса слоя переполнена: потеря посчитана и видна событием с пометкой полосы; основа не пострадала.
#[test]
fn lane_overflow_is_counted_reported_with_its_lane_and_base_is_unaffected() {
    let temp = TempDir::new("stab-overflow");
    // Полоса на 4 записи, поток записи просыпается раз в секунду: пока тест отдаёт записи, полоса не вычерпана.
    let config = JournalConfig {
        stabilization_queue_capacity: 4,
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable_stabilization(&service, WarpGridDetail::SummaryOnly);
    let sink = service.sink();
    let path = begin(&service, "stab-overflow.mov");

    const EMITTED: u64 = 40;
    for frame_id in 0..EMITTED {
        sink.emit_stabilization(|| Ok(StabilizationRecord::StabFrame(stab::frame(frame_id))));
        sink.emit_base(|| camera_frame(frame_id));
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    let written = lines_of_kind(&lines, "stab_frame").len() as u64;
    let lost = lost_on(&lines, "stabilization");
    assert!(lost > 0, "полоса на 4 места обязана переполниться");
    assert_eq!(written + lost, EMITTED, "записано + потеряно = отдано");
    assert_eq!(written, 4, "поместились ровно места полосы");
    assert_eq!(
        lines_of_kind(&lines, "camera_frame").len() as u64,
        EMITTED,
        "основная очередь целая: ни одной потери основы"
    );
    assert_eq!(lost_on(&lines, "base"), 0);
    assert_eq!(lost_on(&lines, "summary"), 0, "чужая полоса не пострадала");
    assert_eq!(footer_of(&lines)["records_lost"], lost);
    assert_eq!(footer_of(&lines)["counts"]["stab_frame"], written);
    assert_eq!(summary.records_lost, lost);
    // Уцелели самые первые записи, и порядок кадров сохранён.
    let kept: Vec<u64> = lines_of_kind(&lines, "stab_frame")
        .iter()
        .map(|line| line["frame_id"].as_u64().unwrap())
        .collect();
    assert_eq!(kept, vec![0, 1, 2, 3]);
}

/// Записи слоя, отданные до `begin`, попадают в предысторию так же, как основа и сводки.
#[test]
fn prehistory_carries_lane_records_before_the_recording_starts() {
    let temp = TempDir::new("stab-prehistory");
    let service = service_in(temp.path(), fast_config());
    enable_stabilization(&service, WarpGridDetail::Full);
    let sink = service.sink();

    sink.emit_base(|| camera_frame(1));
    sink.emit_stabilization_config(|| Ok(stab::config()));
    sink.emit_stabilization(|| Ok(StabilizationRecord::StabInput(stab::input(1))));
    sink.emit_stabilization(|| Ok(StabilizationRecord::GyroSamples(stab::gyro(1_000_000, 4))));
    std::thread::sleep(std::time::Duration::from_millis(60)); // поток записи вычерпал очереди в предысторию
    let path = begin(&service, "stab-pre.mov");
    sink.emit_stabilization(|| Ok(StabilizationRecord::StabFrame(stab::frame(1))));
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(
        lines[0]["prehistory_records"], 4,
        "основа, конфигурация и две записи слоя"
    );
    let kinds: Vec<&str> = lines[1..5].iter().map(|line| line["k"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"stab_input") && kinds.contains(&"gyro_samples") && kinds.contains(&"stab_config"));
    assert_eq!(
        lines_of_kind(&lines, "stab_frame").len(),
        1,
        "запись после старта идёт следом"
    );
    assert_eq!(lines[1..5].iter().filter(|line| line["k"] == "stab_input").count(), 1);
    assert_eq!(footer_of(&lines)["counts"]["gyro_samples"], 1);
}

/// Запись, которую нельзя собрать (сетка крупнее ёмкости), не пропадает молча и не мешает соседним.
#[test]
fn a_record_that_cannot_be_built_is_counted_as_lost_on_the_lane() {
    let temp = TempDir::new("stab-malformed");
    let service = service_in(temp.path(), fast_config());
    enable_stabilization(&service, WarpGridDetail::Full);
    let sink = service.sink();
    let path = begin(&service, "malformed.mov");

    sink.emit_stabilization(|| {
        let too_large = vec![0.0f32; 18 * 18 * 2];
        StabGridRecord::new(2, 1, 1, 1, 18, 18, &too_large).map(StabilizationRecord::StabGrid)
    });
    sink.emit_stabilization_config(|| Err(StabRecordError::SpecNotObject));
    sink.emit_stabilization(|| Ok(StabilizationRecord::StabFrame(stab::frame(2))));
    let summary = end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines_of_kind(&lines, "stab_frame").len(), 1, "годная запись записана");
    assert!(lines_of_kind(&lines, "stab_grid").is_empty());
    assert_eq!(lost_on(&lines, "stabilization"), 2, "обе несобранные записи посчитаны");
    assert_eq!(summary.records_lost, 2);
}

/// E31: событие `stabilization_degraded` несёт ключ кадра и причину (ключ необязателен).
#[test]
fn stabilization_degraded_event_carries_frame_key_and_cause_also_without_a_key() {
    let temp = TempDir::new("stab-degraded-event");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "degraded.mov");

    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::StabilizationDegradedAt {
            seq: Some(7),
            sensor_ns: Some(700),
            cause: StabilizationCause::GyroGap,
        })
    });
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::StabilizationDegradedAt {
            seq: None,
            sensor_ns: None,
            cause: StabilizationCause::NoGeometry,
        })
    });
    end(&service);

    let lines = read_lines(&path);
    let events: Vec<Value> = lines
        .iter()
        .filter(|line| line["event"] == "stabilization_degraded")
        .map(without_stamp)
        .collect();
    assert_eq!(
        events,
        vec![
            json!({"k": "event", "event": "stabilization_degraded", "seq": 7, "sensor_ns": 700, "cause": "gyro_gap"}),
            json!({"k": "event", "event": "stabilization_degraded", "cause": "no_geometry"}),
        ]
    );
    assert_eq!(
        footer_of(&lines)["events"]["stabilization_degraded"],
        2,
        "итог считает каждое событие"
    );
}
