#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Слои `exposure`, `white`, `focus` через настоящую службу журнала: приёмник, полоса `three_a`, файл, заголовок, итог,
//! предыстория, переполнение и плитки замера. Только публичный API crate-а.

mod common;

use std::cell::Cell;
use std::time::Duration;

use common::three_a as sample;
use common::{TempDir, begin, camera_frame, end, fast_config, read_lines, service_in};
use frame_journal::record::{
    AE_ADJUSTMENT_CAPACITY, ExposureRecord, FocusRecord, InlineList, StaticLabel, ThreeARecord, ThreeARecordError,
    WhiteRecord, WhiteSourceName,
};
use frame_journal::{
    DEFAULT_THREE_A_QUEUE_CAPACITY, JournalConfig, JournalDesired, JournalLayer, JournalService, JournalSink,
    JournalSummaryGrid, LayerSet, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey, SummaryGridSide, SummaryShape,
    SummaryUnit,
};
use serde_json::{Value, json};

fn layer_set(layers: &[JournalLayer]) -> LayerSet {
    layers.iter().fold(LayerSet::empty(), |set, layer| set.with(*layer))
}

fn enable(service: &JournalService, layers: &[JournalLayer]) {
    service.set_desired(JournalDesired::enabled(layer_set(layers)));
}

fn lines_of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["k"] == kind).collect()
}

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

fn emit_one_of_each_layer(sink: &JournalSink, seq: u64) {
    sink.emit_exposure(|| Ok(ExposureRecord::AeFrame(sample::ae_frame_bare(seq))));
    sink.emit_white(|| Ok(WhiteRecord::WhiteHint(sample::white_hint(seq))));
    sink.emit_focus(|| Ok(FocusRecord::FocusFrame(sample::focus_frame(seq))));
}

#[test]
fn all_three_layers_off_build_nothing_and_write_nothing_but_base() {
    let temp = TempDir::new("three-a-off");
    let service = service_in(temp.path(), fast_config());
    enable(&service, &[]);
    let sink = service.sink();
    let path = begin(&service, "off.mov");

    let make_calls = Cell::new(0);
    sink.emit_exposure(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(ExposureRecord::AeFrame(sample::ae_frame(1)))
    });
    sink.emit_white(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(WhiteRecord::WhiteFrame(sample::white_frame(1)))
    });
    sink.emit_focus(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(FocusRecord::FocusFrame(sample::focus_frame(1)))
    });
    sink.emit_base(|| camera_frame(1));
    let summary = end(&service);

    assert_eq!(make_calls.get(), 0, "выключенные слои не вызывают make");
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!([]));
    for kind in ["ae_frame", "white_frame", "focus_frame"] {
        assert!(lines_of_kind(&lines, kind).is_empty(), "{kind}");
        assert!(footer_of(&lines)["counts"].get(kind).is_none(), "{kind}");
    }
    assert_eq!(lines_of_kind(&lines, "camera_frame").len(), 1, "основа пишется");
    assert_eq!(summary.records_lost, 0);
}

/// Каждый метод стоит на воротах СВОЕГО слоя: включённый соседний слой не открывает чужие ворота.
#[test]
fn each_emit_method_is_gated_by_its_own_layer_only() {
    let temp = TempDir::new("three-a-gates");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();

    for (layer, name, written_kind) in [
        (JournalLayer::Exposure, "exposure", "ae_frame"),
        (JournalLayer::White, "white", "white_hint"),
        (JournalLayer::Focus, "focus", "focus_frame"),
    ] {
        enable(&service, &[layer]);
        let path = begin(&service, &format!("{name}-only.mov"));
        let foreign_calls = Cell::new(0);
        // Чужие слои: make не вызывается, записей нет.
        if layer != JournalLayer::Exposure {
            sink.emit_exposure(|| {
                foreign_calls.set(foreign_calls.get() + 1);
                Ok(ExposureRecord::AeFrame(sample::ae_frame_bare(1)))
            });
        }
        if layer != JournalLayer::White {
            sink.emit_white(|| {
                foreign_calls.set(foreign_calls.get() + 1);
                Ok(WhiteRecord::WhiteHint(sample::white_hint(1)))
            });
        }
        if layer != JournalLayer::Focus {
            sink.emit_focus(|| {
                foreign_calls.set(foreign_calls.get() + 1);
                Ok(FocusRecord::FocusFrame(sample::focus_frame(1)))
            });
        }
        // Свой слой пишется.
        match layer {
            JournalLayer::Exposure => sink.emit_exposure(|| Ok(ExposureRecord::AeFrame(sample::ae_frame_bare(1)))),
            JournalLayer::White => sink.emit_white(|| Ok(WhiteRecord::WhiteHint(sample::white_hint(1)))),
            _ => sink.emit_focus(|| Ok(FocusRecord::FocusFrame(sample::focus_frame(1)))),
        }
        end(&service);

        assert_eq!(foreign_calls.get(), 0, "{name}: чужие ворота закрыты");
        let lines = read_lines(&path);
        assert_eq!(lines[0]["layers"], json!([name]));
        let kinds: Vec<&str> = lines
            .iter()
            .filter_map(|line| line["k"].as_str())
            .filter(|kind| ["ae_frame", "white_hint", "focus_frame"].contains(kind))
            .collect();
        assert_eq!(kinds, vec![written_kind], "{name}: пишется только свой вид");
    }
}

#[test]
fn a_disconnected_sink_and_a_switched_off_journal_never_call_make() {
    let make_calls = Cell::new(0);
    let disabled = JournalSink::disabled();
    emit_counting(&disabled, &make_calls);

    let temp = TempDir::new("three-a-journal-off");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();
    enable(
        &service,
        &[JournalLayer::Exposure, JournalLayer::White, JournalLayer::Focus],
    );
    assert!(sink.is_layer_active(JournalLayer::Exposure));
    service.set_desired(JournalDesired::disabled());
    emit_counting(&sink, &make_calls);
    assert_eq!(make_calls.get(), 0);
}

fn emit_counting(sink: &JournalSink, make_calls: &Cell<u32>) {
    sink.emit_exposure(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(ExposureRecord::AeFrame(sample::ae_frame(1)))
    });
    sink.emit_white(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(WhiteRecord::WhiteFrame(sample::white_frame(1)))
    });
    sink.emit_focus(|| {
        make_calls.set(make_calls.get() + 1);
        Ok(FocusRecord::FocusFrame(sample::focus_frame(1)))
    });
}

#[test]
fn every_kind_reaches_the_file_with_exact_text_in_emission_order_and_footer_counts() {
    let temp = TempDir::new("three-a-all-kinds");
    let service = service_in(temp.path(), fast_config());
    enable(
        &service,
        &[JournalLayer::Exposure, JournalLayer::White, JournalLayer::Focus],
    );
    let sink = service.sink();
    let path = begin(&service, "kinds.mov");

    let records: Vec<ThreeARecord> = vec![
        ExposureRecord::AeFrame(sample::ae_frame(5)).into(),
        ExposureRecord::AeMetering(sample::ae_metering(5)).into(),
        ExposureRecord::AeProposalReview(sample::ae_proposal_review()).into(),
        ExposureRecord::AeRequest(sample::ae_request(1)).into(),
        ExposureRecord::AePointReleased(sample::ae_point_released()).into(),
        ExposureRecord::ExposureFrame(sample::exposure_frame(5)).into(),
        WhiteRecord::WhiteFrame(sample::white_frame(5)).into(),
        WhiteRecord::WhiteState(sample::white_state()).into(),
        WhiteRecord::WhiteHint(sample::white_hint(5)).into(),
        FocusRecord::FocusFrame(sample::focus_frame(5)).into(),
        FocusRecord::FocusState(sample::focus_state()).into(),
    ];
    let mut expected_text = Vec::new();
    for record in &records {
        match record {
            ThreeARecord::Exposure(record) => sink.emit_exposure(|| Ok(*record)),
            ThreeARecord::White(record) => sink.emit_white(|| Ok(*record)),
            ThreeARecord::Focus(record) => sink.emit_focus(|| Ok(*record)),
        }
        expected_text.push(serde_json::to_string(record).unwrap());
        // Метки времени строго растут: слияние полос не зависит от равных меток.
        std::thread::sleep(Duration::from_millis(1));
    }
    let summary = end(&service);

    let text = std::fs::read_to_string(&path).unwrap();
    let written: Vec<String> = text
        .lines()
        .filter(|line| {
            let value: Value = serde_json::from_str(line).unwrap();
            records.iter().any(|record| value["k"] == record.kind_name())
        })
        .map(|line| {
            // Снимаем метку `t` и сквозной номер `n`: `{"t":123,"n":4,"k":...` → `{"k":...`.
            let after_stamp = line.splitn(3, ',').nth(2).unwrap();
            format!("{{{after_stamp}")
        })
        .collect();
    assert_eq!(written, expected_text, "точные строки в порядке отдачи");

    // Строки, прочитанные обратно инструментом, равны отданным записям.
    let read_back: Vec<ThreeARecord> = text
        .lines()
        .filter_map(|line| ThreeARecord::parse_line(line).ok())
        .map(|(_, record)| record)
        .collect();
    assert_eq!(read_back, records);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!(["exposure", "white", "focus"]));
    let counts = &footer_of(&lines)["counts"];
    for record in &records {
        assert_eq!(counts[record.kind_name()], 1, "{}", record.kind_name());
    }
    assert_eq!(summary.records_lost, 0);
}

/// Полоса `three_a` переполнена: потеря посчитана и видна событием с пометкой полосы; остальные полосы целы.
#[test]
fn lane_overflow_is_counted_reported_with_the_three_a_lane_and_other_lanes_are_unaffected() {
    let temp = TempDir::new("three-a-overflow");
    // Полоса на 4 записи, поток записи просыпается раз в секунду: пока тест отдаёт записи, полоса не вычерпана.
    let config = JournalConfig {
        three_a_queue_capacity: 4,
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable(&service, &[JournalLayer::Exposure]);
    let sink = service.sink();
    let path = begin(&service, "three-a-overflow.mov");

    const EMITTED: u64 = 40;
    for seq in 0..EMITTED {
        sink.emit_exposure(|| Ok(ExposureRecord::AeFrame(sample::ae_frame_bare(seq))));
        sink.emit_base(|| camera_frame(seq));
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    let written = lines_of_kind(&lines, "ae_frame").len() as u64;
    let lost = lost_on(&lines, "three_a");
    assert!(lost > 0, "полоса на 4 места обязана переполниться");
    assert_eq!(written + lost, EMITTED, "записано + потеряно = отдано");
    assert_eq!(written, 4, "поместились ровно места полосы");
    assert_eq!(
        lines_of_kind(&lines, "camera_frame").len() as u64,
        EMITTED,
        "основная очередь целая: ни одной потери основы"
    );
    assert_eq!(lost_on(&lines, "base"), 0);
    assert_eq!(summary.records_lost, lost);
}

/// Запись, которую не удалось собрать, не молчит: она считается потерянной на полосе `three_a`, остальные пишутся.
#[test]
fn a_record_that_cannot_be_built_is_counted_as_lost_on_the_three_a_lane() {
    let temp = TempDir::new("three-a-malformed");
    let service = service_in(temp.path(), fast_config());
    enable(&service, &[JournalLayer::White]);
    let sink = service.sink();
    let path = begin(&service, "malformed.mov");

    let too_long = "n".repeat(frame_journal::record::WHITE_SOURCE_NAME_CAPACITY + 1);
    sink.emit_white(|| {
        let source = WhiteSourceName::new(&too_long)?;
        let mut record = sample::white_state();
        record.held.origin = frame_journal::record::WhiteOriginRecord::Source { source };
        Ok(WhiteRecord::WhiteState(record))
    });
    sink.emit_white(|| Ok::<_, ThreeARecordError>(WhiteRecord::WhiteHint(sample::white_hint(1))));
    let summary = end(&service);

    let lines = read_lines(&path);
    assert!(
        lines_of_kind(&lines, "white_state").is_empty(),
        "негодная запись в файл не попала"
    );
    assert_eq!(lines_of_kind(&lines, "white_hint").len(), 1, "годная запись цела");
    assert_eq!(lost_on(&lines, "three_a"), 1);
    assert_eq!(summary.records_lost, 1);
}

/// Поправок запроса больше ёмкости записи: запись не собрана, потеря видна на полосе `three_a`, соседние пишутся.
#[test]
fn an_ae_request_with_too_many_adjustments_is_counted_as_lost_not_truncated() {
    let temp = TempDir::new("three-a-adjustments");
    let service = service_in(temp.path(), fast_config());
    enable(&service, &[JournalLayer::Exposure]);
    let sink = service.sink();
    let path = begin(&service, "adjustments.mov");

    let adjustment = sample::ae_request(1).split.adjustments.iter().next().unwrap();
    sink.emit_exposure(|| {
        let mut record = sample::ae_request(1);
        record.split.adjustments = InlineList::from_items(&[adjustment; AE_ADJUSTMENT_CAPACITY + 1])?;
        Ok(ExposureRecord::AeRequest(record))
    });
    sink.emit_exposure(|| Ok(ExposureRecord::AeRequest(sample::ae_request_full_adjustments())));
    end(&service);

    let lines = read_lines(&path);
    let requests = lines_of_kind(&lines, "ae_request");
    assert_eq!(requests.len(), 1, "записана только запись, что влезла");
    assert_eq!(requests[0]["ticket"], 9);
    assert_eq!(
        requests[0]["split"]["adjustments"].as_array().unwrap().len(),
        AE_ADJUSTMENT_CAPACITY
    );
    assert_eq!(lost_on(&lines, "three_a"), 1);
}

/// Предыстория: записи слоёв, отданные до начала записи, попадают в файл сразу после заголовка, в своём порядке.
#[test]
fn three_a_records_emitted_before_the_recording_are_in_the_prehistory() {
    let temp = TempDir::new("three-a-prehistory");
    let service = service_in(
        temp.path(),
        JournalConfig {
            prehistory_ms: 10_000,
            ..fast_config()
        },
    );
    enable(
        &service,
        &[JournalLayer::Exposure, JournalLayer::White, JournalLayer::Focus],
    );
    let sink = service.sink();

    for seq in 1..=3 {
        emit_one_of_each_layer(&sink, seq);
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(100)); // поток записи успел вычерпать полосу в предысторию
    let path = begin(&service, "pre.mov");
    emit_one_of_each_layer(&sink, 4);
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["prehistory_records"], 9, "три слоя × три кадра");
    for (kind, key) in [("ae_frame", "seq"), ("white_hint", "seq"), ("focus_frame", "seq")] {
        let seqs: Vec<u64> = lines_of_kind(&lines, kind)
            .iter()
            .map(|line| line[key].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![1, 2, 3, 4], "{kind}: предыстория и запись подряд");
    }
}

/// Плитки замера AE (`ae_tiles`): сетка автоматики 32×24 идёт «как есть», хотя сетка зон сводки выбрана 4×4 (E19).
#[test]
fn ae_tiles_summary_keeps_the_automatic_grid_while_the_owner_grid_is_four_by_four() {
    let temp = TempDir::new("three-a-ae-tiles");
    let service = service_in(temp.path(), fast_config());
    service.set_desired(
        JournalDesired::enabled(layer_set(&[JournalLayer::Exposure]))
            .with_summary_grid(JournalSummaryGrid::square(SummaryGridSide::new(4).unwrap())),
    );
    let sink = service.sink();
    assert_eq!(
        sink.summary_grid(),
        JournalSummaryGrid::square(SummaryGridSide::new(4).unwrap())
    );
    let path = begin(&service, "ae-tiles.mov");

    const COLUMNS: u32 = 32;
    const ROWS: u32 = 24;
    const FIELDS: &[&str] = &["sum_r", "sum_g", "sum_b", "used_cells", "saturated_cells"];
    let tiles = || {
        let grid = JournalSummaryGrid::new(
            SummaryGridSide::new(COLUMNS).unwrap(),
            SummaryGridSide::new(ROWS).unwrap(),
        );
        // Слово: номер зоны × 10 + номер поля — по числу видно, чьё оно.
        let words: Vec<u32> = (0..grid.zone_count())
            .flat_map(|zone| (0..FIELDS.len()).map(move |field| zone as u32 * 10 + field as u32))
            .collect();
        ShaderSummaryRecord::new(
            SummaryFrameKey {
                seq: 7,
                sensor_ns: 7_000,
                slot: 1,
            },
            SummaryShape {
                stage: StaticLabel::new("ae_tiles"),
                variant: StaticLabel::new("awb_ae_stats"),
                unit: SummaryUnit::Cell,
                field_names: FIELDS,
                grid,
                extent: SummaryExtent {
                    width: 1536,
                    height: 1152,
                },
                group: SummaryExtent { width: 1, height: 1 },
            },
            &words,
        )
    };
    sink.emit_shader_summary(JournalLayer::Exposure, tiles);
    // Слой `white` выключен: сводка с его ключом не собирается.
    let white_calls = Cell::new(0);
    sink.emit_shader_summary(JournalLayer::White, || {
        white_calls.set(white_calls.get() + 1);
        tiles()
    });
    let summary = end(&service);

    assert_eq!(white_calls.get(), 0);
    let lines = read_lines(&path);
    let summaries = lines_of_kind(&lines, "shader_summary");
    assert_eq!(summaries.len(), 1);
    let line = summaries[0];
    assert_eq!(line["stage"], "ae_tiles");
    assert_eq!(line["unit"], "cell");
    assert_eq!(line["grid"], json!([32, 24]), "сетка автоматики, а не 4×4 владельца");
    assert_eq!(line["group"], json!([1, 1]));
    assert_eq!(line["extent"], json!([1536, 1152]));
    let zones = line["zones"].as_object().unwrap();
    assert_eq!(zones.len(), 5);
    for (field_index, field) in FIELDS.iter().enumerate() {
        let column = zones[*field].as_array().unwrap();
        assert_eq!(column.len(), (COLUMNS * ROWS) as usize, "{field}: все зоны сетки");
        assert_eq!(column[0], field_index as u64, "{field}: зона 0");
        assert_eq!(column[767], 767 * 10 + field_index as u64, "{field}: последняя зона");
    }
    assert_eq!(summary.records_lost, 0);
}

#[test]
fn the_default_lane_capacity_is_the_documented_one() {
    assert_eq!(DEFAULT_THREE_A_QUEUE_CAPACITY, 256);
    assert_eq!(JournalConfig::default().three_a_queue_capacity, 256);
}
