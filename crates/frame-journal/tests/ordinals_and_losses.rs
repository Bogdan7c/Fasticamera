#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Сквозной номер записи `n` (E134) и потери, называющие себя (E139): через настоящую службу журнала и файл.

mod common;

use std::collections::BTreeSet;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, service_in, summary_record};
use common::{processing, stab, three_a};
use frame_journal::input_reader::{JournalInputs, parse_journal_inputs};
use frame_journal::record::{
    ActionRecord, BaseRecord, DenoiseRecord, ExposureRecord, StabilizationRecord, StabilizationRecord as Stab,
};
use frame_journal::{
    JournalConfig, JournalDesired, JournalLayer, JournalSink, JournalSummaryGrid, LayerSet, WarpGridDetail,
};
use serde_json::Value;

fn numbers_of(lines: &[Value]) -> Vec<u64> {
    lines
        .iter()
        .filter(|line| line["k"] != "header" && line["k"] != "footer")
        .map(|line| line["n"].as_u64().unwrap_or_else(|| panic!("у строки нет n: {line}")))
        .collect()
}

fn every_layer() -> LayerSet {
    LayerSet::empty()
        .with(JournalLayer::ProcessingZoom)
        .with(JournalLayer::SpeedEncoder)
        .with(JournalLayer::Stabilization)
        .with(JournalLayer::Denoise)
        .with(JournalLayer::Exposure)
        .with(JournalLayer::White)
        .with(JournalLayer::Focus)
}

/// Отдаёт по записи в каждую полосу приёмника (основная, сводки, `stabilization`, `processing`, `three_a`).
fn emit_into_every_lane(sink: &JournalSink, seq: u64) {
    sink.emit_base(|| camera_frame(seq));
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
        summary_record(seq, JournalSummaryGrid::DEFAULT)
    });
    sink.emit_stabilization(|| Ok(Stab::StabFrame(stab::frame(seq))));
    sink.emit_denoise(|| Ok(DenoiseRecord::DenoiseFrame(processing::folded_frame(seq))));
    sink.emit_exposure(|| Ok(ExposureRecord::AeFrame(three_a::ae_frame(seq))));
}

#[test]
fn every_line_but_header_and_footer_has_a_gap_free_number_across_all_lanes() {
    let temp = TempDir::new("ordinals-lanes");
    let service = service_in(temp.path(), fast_config());
    service.set_desired(JournalDesired::enabled(every_layer()));
    let sink = service.sink();
    let path = begin(&service, "ordinals.mov");
    for seq in 1..=20 {
        emit_into_every_lane(&sink, seq);
    }
    sink.emit_stabilization_config(|| Ok(stab::config()));
    service.note_panic("render", "boom");
    end(&service);

    let lines = read_lines(&path);
    assert!(lines.first().unwrap().get("n").is_none(), "у заголовка номера нет");
    assert!(lines.last().unwrap().get("n").is_none(), "у итога номера нет");
    let mut numbers = numbers_of(&lines);
    let count = numbers.len() as u64;
    numbers.sort_unstable();
    let before_dedup = numbers.len();
    numbers.dedup();
    assert_eq!(numbers.len(), before_dedup, "номера не повторяются");
    assert_eq!(
        numbers.last().unwrap() - numbers.first().unwrap() + 1,
        count,
        "номера идут подряд, без дыр: потерь не было"
    );
    // Все пять полос и собственные события журнала получили номера.
    for kind in [
        "camera_frame",
        "shader_summary",
        "stab_frame",
        "denoise_frame",
        "ae_frame",
        "stab_config",
    ] {
        assert!(lines.iter().any(|line| line["k"] == kind), "{kind} не записан");
    }
    assert!(lines.iter().any(|line| line["event"] == "panic" && line["n"].is_u64()));
    // Файл остался слиянием по метке времени: порядок строк не менялся ради номеров.
    let stamps: Vec<u64> = lines
        .iter()
        .filter(|line| line.get("n").is_some())
        .map(|line| line["t"].as_u64().unwrap())
        .collect();
    assert!(
        stamps.windows(2).all(|pair| pair[0] <= pair[1]),
        "порядок строк — по времени"
    );
}

#[test]
fn numbers_keep_growing_across_files_and_a_dropped_stab_grid_takes_none() {
    let temp = TempDir::new("ordinals-files");
    let service = service_in(temp.path(), fast_config());
    service.set_desired(
        JournalDesired::enabled(LayerSet::empty().with(JournalLayer::Stabilization))
            .with_warp_grid(WarpGridDetail::SummaryOnly),
    );
    let sink = service.sink();

    let first = begin(&service, "first.mov");
    sink.emit_base(|| camera_frame(1));
    // Полная сетка не запрошена: запись отбрасывается до очереди и номера не получает.
    sink.emit_stabilization(|| Ok(StabilizationRecord::StabGrid(stab::grid(1, 3, 3))));
    sink.emit_base(|| camera_frame(2));
    end(&service);
    let first_lines = read_lines(&first);
    let first_numbers = numbers_of(&first_lines);
    assert!(first_lines.iter().all(|line| line["k"] != "stab_grid"));
    assert_eq!(
        first_numbers.last().unwrap() - first_numbers.first().unwrap() + 1,
        first_numbers.len() as u64,
        "отброшенная сетка не оставила дыры"
    );

    let second = begin(&service, "second.mov");
    sink.emit_base(|| camera_frame(3));
    end(&service);
    let second_numbers = numbers_of(&read_lines(&second));
    assert!(
        second_numbers.first().unwrap() > first_numbers.last().unwrap(),
        "счётчик не сбрасывается между файлами: {first_numbers:?} → {second_numbers:?}"
    );
}

/// Что известно о потере по событиям `journal_records_lost` полосы `lane` (основная — без поля `lane`).
struct ReportedLoss {
    count: u64,
    first_n: Option<u64>,
    last_n: Option<u64>,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    first_sensor_ns: Option<i64>,
    last_sensor_ns: Option<i64>,
    without_frame_key: u64,
}

fn reported_loss(lines: &[Value], lane: &str) -> ReportedLoss {
    let events: Vec<&Value> = lines
        .iter()
        .filter(|line| line["event"] == "journal_records_lost")
        .filter(|line| line["lane"].as_str().unwrap_or("base") == lane)
        .collect();
    let min_of = |values: Vec<u64>| values.into_iter().min();
    let max_of = |values: Vec<u64>| values.into_iter().max();
    let numbers = |key: &str| {
        events
            .iter()
            .filter_map(|event| event[key].as_u64())
            .collect::<Vec<_>>()
    };
    let frames = |key: &str, field: &str| {
        events
            .iter()
            .filter_map(|event| event[key][field].as_i64())
            .collect::<Vec<_>>()
    };
    ReportedLoss {
        count: events.iter().map(|event| event["count"].as_u64().unwrap()).sum(),
        first_n: min_of(numbers("first_n")),
        last_n: max_of(numbers("last_n")),
        first_seq: min_of(frames("first_frame", "seq").iter().map(|v| *v as u64).collect()),
        last_seq: max_of(frames("last_frame", "seq").iter().map(|v| *v as u64).collect()),
        first_sensor_ns: frames("first_frame", "sensor_ns").into_iter().min(),
        last_sensor_ns: frames("last_frame", "sensor_ns").into_iter().max(),
        without_frame_key: events
            .iter()
            .map(|event| event["without_frame_key"].as_u64().unwrap_or(0))
            .sum(),
    }
}

fn overflow_config() -> JournalConfig {
    JournalConfig {
        queue_capacity: 8,
        summary_queue_capacity: 2,
        stabilization_queue_capacity: 8,
        processing_queue_capacity: 8,
        three_a_queue_capacity: 8,
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    }
}

/// Основная очередь: потерянные записи названы номерами и кадрами, а записи без ключа кадра — счётчиком.
#[test]
fn an_overflowing_base_queue_names_exactly_the_numbers_and_frames_that_were_lost() {
    let temp = TempDir::new("loss-base");
    let service = service_in(temp.path(), overflow_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "loss-base.mov");

    const FRAMES: u64 = 40;
    for seq in 0..FRAMES {
        sink.emit_base(|| camera_frame(seq)); // номер 2·seq + n0, ключ кадра есть
        sink.emit_base(|| BaseRecord::Action(ActionRecord::PhotoInRecording)); // номер 2·seq + n0 + 1, ключа кадра нет
    }
    end(&service);

    let lines = read_lines(&path);
    let written: BTreeSet<u64> = lines
        .iter()
        .filter(|line| line["k"] == "camera_frame" || line["k"] == "action")
        .map(|line| line["n"].as_u64().unwrap())
        .collect();
    let first_frame_n = lines
        .iter()
        .find(|line| line["k"] == "camera_frame" && line["seq"] == 0)
        .expect("первая запись всегда проходит в пустую очередь")["n"]
        .as_u64()
        .unwrap();
    let emitted: Vec<u64> = (first_frame_n..first_frame_n + 2 * FRAMES).collect();
    let lost_numbers: Vec<u64> = emitted.iter().copied().filter(|n| !written.contains(n)).collect();
    assert!(lost_numbers.len() > 20, "очередь на 8 записей обязана переполниться");
    // Потерянные кадры и действия: чётное смещение от первого номера — кадр `seq = смещение / 2`.
    let lost_frames: Vec<u64> = lost_numbers
        .iter()
        .filter(|n| (**n - first_frame_n) % 2 == 0)
        .map(|n| (n - first_frame_n) / 2)
        .collect();
    let lost_actions = lost_numbers.len() - lost_frames.len();

    let reported = reported_loss(&lines, "base");

    assert_eq!(reported.count, lost_numbers.len() as u64);
    assert_eq!(reported.first_n, lost_numbers.first().copied());
    assert_eq!(reported.last_n, lost_numbers.last().copied());
    assert_eq!(reported.first_seq, lost_frames.iter().min().copied());
    assert_eq!(reported.last_seq, lost_frames.iter().max().copied());
    assert_eq!(
        reported.first_sensor_ns,
        lost_frames.iter().min().map(|seq| 1_000 * *seq as i64)
    );
    assert_eq!(
        reported.last_sensor_ns,
        lost_frames.iter().max().map(|seq| 1_000 * *seq as i64)
    );
    assert_eq!(
        reported.without_frame_key, lost_actions as u64,
        "действия ключа кадра не имеют"
    );

    // Тот же факт видит читатель входов: дыра в номерах ровно на потерянных записях.
    let text = std::fs::read_to_string(&path).unwrap();
    let JournalInputs::Available { ordinal_gaps, .. } = parse_journal_inputs(&text).unwrap() else {
        panic!("ждали входы");
    };
    let gap_numbers: Vec<u64> = ordinal_gaps
        .iter()
        .flat_map(|gap| gap.first_missing..=gap.last_missing)
        .filter(|n| *n >= first_frame_n && *n < first_frame_n + 2 * FRAMES)
        .collect();
    assert_eq!(gap_numbers, lost_numbers, "дыры в `n` совпали с названными потерями");
}

/// Каждая из четырёх остальных полос называет свои потери так же.
fn assert_lane_names_its_losses(
    lane: &str,
    kind: &str,
    layers: LayerSet,
    emit: impl Fn(&JournalSink, u64),
    sensor_ns_of: impl Fn(u64) -> i64,
) {
    let temp = TempDir::new(&format!("loss-{lane}"));
    let service = service_in(temp.path(), overflow_config());
    service.set_desired(JournalDesired::enabled(layers));
    let sink = service.sink();
    let path = begin(&service, "loss-lane.mov");
    const EMITTED: u64 = 40;
    for seq in 1..=EMITTED {
        emit(&sink, seq);
    }
    end(&service);

    let lines = read_lines(&path);
    let written: BTreeSet<u64> = lines
        .iter()
        .filter(|line| line["k"] == kind)
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    let first_n = lines
        .iter()
        .find(|line| line["k"] == kind && line["seq"] == 1)
        .unwrap_or_else(|| panic!("{lane}: первая запись всегда проходит"))["n"]
        .as_u64()
        .unwrap();
    let lost_seqs: Vec<u64> = (1..=EMITTED).filter(|seq| !written.contains(seq)).collect();
    assert!(!lost_seqs.is_empty(), "{lane}: полоса обязана переполниться");

    let reported = reported_loss(&lines, lane);

    assert_eq!(reported.count, lost_seqs.len() as u64, "{lane}");
    assert_eq!(reported.first_n, Some(first_n + lost_seqs[0] - 1), "{lane}");
    assert_eq!(reported.last_n, Some(first_n + lost_seqs.last().unwrap() - 1), "{lane}");
    assert_eq!(reported.first_seq, lost_seqs.first().copied(), "{lane}");
    assert_eq!(reported.last_seq, lost_seqs.last().copied(), "{lane}");
    assert_eq!(reported.first_sensor_ns, Some(sensor_ns_of(lost_seqs[0])), "{lane}");
    assert_eq!(
        reported.last_sensor_ns,
        Some(sensor_ns_of(*lost_seqs.last().unwrap())),
        "{lane}"
    );
    assert_eq!(reported.without_frame_key, 0, "{lane}");
}

#[test]
fn every_other_lane_names_its_lost_numbers_and_frames_too() {
    assert_lane_names_its_losses(
        "summary",
        "shader_summary",
        LayerSet::empty().with(JournalLayer::ProcessingZoom),
        |sink, seq| {
            sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
                summary_record(seq, JournalSummaryGrid::DEFAULT)
            });
        },
        |seq| 1_000 * seq as i64,
    );
    assert_lane_names_its_losses(
        "stabilization",
        "stab_frame",
        LayerSet::empty().with(JournalLayer::Stabilization),
        // `stab::frame(id)`: `seq = 100 + id`; чтобы ключ был «1…», подаём кадр с номером, от которого seq = нужный.
        |sink, seq| {
            let mut frame = stab::frame(seq);
            frame.seq = seq;
            frame.sensor_ns = 1_000 * seq as i64;
            sink.emit_stabilization(|| Ok(Stab::StabFrame(frame)));
        },
        |seq| 1_000 * seq as i64,
    );
    assert_lane_names_its_losses(
        "processing",
        "denoise_frame",
        LayerSet::empty().with(JournalLayer::Denoise),
        |sink, seq| sink.emit_denoise(|| Ok(DenoiseRecord::DenoiseFrame(processing::folded_frame(seq)))),
        |seq| 1_000 * seq as i64,
    );
    assert_lane_names_its_losses(
        "three_a",
        "ae_frame",
        LayerSet::empty().with(JournalLayer::Exposure),
        |sink, seq| sink.emit_exposure(|| Ok(ExposureRecord::AeFrame(three_a::ae_frame(seq)))),
        |seq| 1_000 * seq as i64,
    );
}

/// Несобранная запись — потеря без номера и без ключа кадра: событие так и говорит.
#[test]
fn an_unbuilt_record_is_a_loss_without_a_number_or_a_frame() {
    let temp = TempDir::new("loss-unbuilt");
    let service = service_in(temp.path(), fast_config());
    service.set_desired(JournalDesired::enabled(
        LayerSet::empty().with(JournalLayer::Stabilization),
    ));
    let sink = service.sink();
    let path = begin(&service, "unbuilt.mov");
    sink.emit_stabilization(|| Err(frame_journal::record::StabRecordError::SpecNotObject));
    end(&service);

    let lines = read_lines(&path);
    let event = lines
        .iter()
        .find(|line| line["event"] == "journal_records_lost")
        .expect("потеря названа событием");
    assert_eq!(event["lane"], "stabilization");
    assert_eq!(event["count"], 1);
    assert_eq!(event["without_frame_key"], 1);
    for absent in ["first_n", "last_n", "first_frame", "last_frame"] {
        assert!(event.get(absent).is_none(), "{absent} не выдумывается: {event}");
    }
}
