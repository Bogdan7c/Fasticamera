//! Слой «Скорость и кодер» через настоящую службу журнала: приёмник, файл, заголовок, итог.

use std::cell::Cell;

use serde_json::Value;

use super::support::{fast_config, read_lines, start_for};
use crate::directory::JournalDirectory;
use crate::layer::{JournalDesired, JournalLayer, LayerSet};
use crate::outcome::{BeginOutcome, EndOutcome};
use crate::record::{
    ActionRecord, BaseRecord, ChargingState, EncoderPresentOutcome, EncoderPresentRecord, EncoderSubmitKind,
    HintReportOutcome, HintTargetUpdate, PerformanceHintRecord, PowerSampleRecord, PowerSource, SpeedEncoderRecord,
    ThermalLevel,
};
use crate::recording::{PerformanceHintMode, PowerAtStart, RecordingJournalEnd, RecordingJournalStart};
use crate::service::JournalService;
use crate::sink::JournalSink;
use crate::test_support::TempDir;

fn service_in(temp: &TempDir) -> JournalService {
    JournalService::new(fast_config(), JournalDirectory::new(temp.path())).unwrap()
}

/// Начинает запись с готовым описанием и возвращает путь файла журнала.
fn begin_with(service: &JournalService, start: RecordingJournalStart) -> std::path::PathBuf {
    match service.begin_recording(start) {
        BeginOutcome::Started { path } => path,
        other => panic!("{other:?}"),
    }
}

fn end(service: &JournalService) {
    assert!(matches!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::Finished(_)
    ));
}

fn speed_layer_only() -> LayerSet {
    LayerSet::empty().with(JournalLayer::SpeedEncoder)
}

fn present_record() -> SpeedEncoderRecord {
    SpeedEncoderRecord::EncoderPresent(EncoderPresentRecord {
        seq: Some(3),
        sensor_ns: 1_000,
        pts_ns: 2_000,
        kind: EncoderSubmitKind::Live,
        present_id: Some(9),
        outcome: EncoderPresentOutcome::Presented,
        present_call_ns: 150,
        in_flight_after: 1,
    })
}

fn hint_record() -> SpeedEncoderRecord {
    SpeedEncoderRecord::PerformanceHint(PerformanceHintRecord {
        seq: 3,
        sensor_ns: 1_000,
        target_ns: 16_000_000,
        actual_ns: 9_000_000,
        cpu_ns: 4_000_000,
        gpu_ns: 5_000_000,
        report: HintReportOutcome::Sent,
        target_update: HintTargetUpdate::Unchanged,
    })
}

fn power_sample() -> BaseRecord {
    BaseRecord::PowerSample(PowerSampleRecord {
        thermal_status: ThermalLevel::Light,
        headroom: Some(0.5),
        battery_temp_dc: Some(312),
        charging: ChargingState::Discharging,
        power_source: PowerSource::Unplugged,
        battery_level_pct: Some(80),
    })
}

fn lines_of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["k"] == kind).collect()
}

fn footer_of(lines: &[Value]) -> &Value {
    let footer = lines.last().expect("в журнале есть строки");
    assert_eq!(footer["k"], "footer");
    footer
}

/// Слой выключен: `make` не вызывается, в файл ничего не попадает, заголовок слой не называет.
#[test]
fn disabled_speed_layer_never_calls_make_and_writes_nothing() {
    let temp = TempDir::new("speed-off");
    let service = service_in(&temp);
    let sink = service.sink();
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));
    let path = begin_with(&service, start_for("off.mov"));

    let make_calls = Cell::new(0);
    sink.emit_speed_encoder(|| {
        make_calls.set(make_calls.get() + 1);
        present_record()
    });
    end(&service);

    assert_eq!(make_calls.get(), 0, "выключенный слой не вызывает make");
    assert!(!sink.is_layer_active(JournalLayer::SpeedEncoder));
    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], serde_json::json!([]));
    assert!(lines_of_kind(&lines, "encoder_present").is_empty());
    assert!(footer_of(&lines)["counts"].get("encoder_present").is_none());
}

/// Журнал выключен целиком (приёмник-пустышка тоже): слой «включён» только вместе с журналом.
#[test]
fn speed_layer_needs_a_live_journal_and_a_disabled_sink_never_calls_make() {
    let make_calls = Cell::new(0);
    JournalSink::disabled().emit_speed_encoder(|| {
        make_calls.set(make_calls.get() + 1);
        present_record()
    });
    assert_eq!(make_calls.get(), 0);

    let temp = TempDir::new("speed-no-journal");
    let service = service_in(&temp);
    let sink = service.sink();
    // Журнал не включён (желание выключено): слой не активен, даже если бы его набор был непустым.
    service.set_desired(JournalDesired::disabled());
    sink.emit_speed_encoder(|| {
        make_calls.set(make_calls.get() + 1);
        present_record()
    });
    assert_eq!(make_calls.get(), 0);
    assert!(!sink.is_layer_active(JournalLayer::SpeedEncoder));
}

/// Слой включён: записи с нужным `k` лежат в файле по порядку отдачи, а `footer.counts` их посчитал.
#[test]
fn enabled_speed_layer_writes_records_and_counts_them() {
    let temp = TempDir::new("speed-on");
    let service = service_in(&temp);
    let sink = service.sink();
    service.set_desired(JournalDesired::enabled(speed_layer_only()));
    let path = begin_with(&service, start_for("on.mov"));

    assert!(sink.is_layer_active(JournalLayer::SpeedEncoder));
    sink.emit_speed_encoder(present_record);
    sink.emit_speed_encoder(hint_record);
    sink.emit_speed_encoder(present_record);
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], serde_json::json!(["speed_encoder"]));
    let kinds: Vec<&str> = lines[1..lines.len() - 1]
        .iter()
        .map(|line| line["k"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["encoder_present", "performance_hint", "encoder_present"]);
    let present = lines_of_kind(&lines, "encoder_present")[0];
    assert_eq!(present["pts_ns"], 2_000);
    assert_eq!(present["present_id"], 9);
    assert_eq!(present["outcome"], "presented");
    assert!(present["t"].as_u64().unwrap() > 0, "метку `t` поставил отправитель");
    assert_eq!(
        footer_of(&lines)["counts"],
        serde_json::json!({"encoder_present": 2, "performance_hint": 1})
    );
}

/// E20: слой не меняет записи основы. Одинаковые основные записи при слое вкл/выкл дают одинаковые строки (без `t` и
/// без сквозного номера `n`: номер общий для всех полос, поэтому записи слоя сдвигают его у соседних записей основы).
#[test]
fn speed_layer_does_not_change_base_records() {
    let base_lines_with = |layers: LayerSet, name: &str| -> Vec<Value> {
        let temp = TempDir::new(name);
        let service = service_in(&temp);
        let sink = service.sink();
        service.set_desired(JournalDesired::enabled(layers));
        let path = begin_with(&service, start_for("base.mov"));
        sink.emit_base(|| BaseRecord::Action(ActionRecord::PhotoInRecording));
        sink.emit_speed_encoder(present_record);
        sink.emit_base(power_sample);
        sink.emit_speed_encoder(hint_record);
        sink.emit_base(|| BaseRecord::Action(ActionRecord::PhotoInRecording));
        end(&service);
        read_lines(&path)
            .into_iter()
            .filter(|line| matches!(line["k"].as_str(), Some("action" | "power_sample")))
            .map(|mut line| {
                let fields = line.as_object_mut().unwrap();
                fields.remove("t");
                fields.remove("n");
                line
            })
            .collect()
    };

    let without_layer = base_lines_with(LayerSet::empty(), "speed-base-off");
    let with_layer = base_lines_with(speed_layer_only(), "speed-base-on");

    assert_eq!(without_layer.len(), 3, "основа пишется при любом наборе слоёв");
    assert_eq!(without_layer, with_layer);
    assert_eq!(without_layer[1]["k"], "power_sample");
}

/// Заголовок: `power_at_start` и `performance_hint` пишутся, когда известны, и не пишутся (нет ключа), когда нет.
#[test]
fn header_carries_power_and_hint_only_when_they_are_known() {
    let temp = TempDir::new("speed-header");
    let service = service_in(&temp);
    service.set_desired(JournalDesired::enabled(LayerSet::empty()));

    let mut known = start_for("known.mov");
    known.power_at_start = Some(PowerAtStart {
        charging: ChargingState::Charging,
        power_source: PowerSource::Usb,
        battery_temp_dc: Some(305),
        battery_level_pct: None,
    });
    known.performance_hint = Some(PerformanceHintMode::VideoStep { target_fraction: 0.75 });
    let known_path = begin_with(&service, known);
    end(&service);
    let known_header = read_lines(&known_path)[0].clone();
    assert_eq!(
        known_header["power_at_start"],
        serde_json::json!({"charging": "charging", "power_source": "usb", "battery_temp_dc": 305})
    );
    assert_eq!(
        known_header["performance_hint"],
        serde_json::json!({"mode": "video_step", "target_fraction": 0.75})
    );

    let mut off = start_for("off.mov");
    off.performance_hint = Some(PerformanceHintMode::Off);
    let off_path = begin_with(&service, off);
    end(&service);
    let off_header = read_lines(&off_path)[0].clone();
    assert_eq!(off_header["performance_hint"], serde_json::json!({"mode": "off"}));
    assert!(off_header.get("power_at_start").is_none(), "{off_header}");

    let unknown_path = begin_with(&service, start_for("unknown.mov"));
    end(&service);
    let unknown_header = read_lines(&unknown_path)[0].clone();
    assert_eq!(unknown_header["k"], "header");
    assert!(unknown_header.get("power_at_start").is_none(), "{unknown_header}");
    assert!(unknown_header.get("performance_hint").is_none(), "{unknown_header}");
}
