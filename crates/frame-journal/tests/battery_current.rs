#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Запись `battery_current`: ток и напряжение батареи доходят до настоящего файла журнала (видео и сцена) с теми же
//! числами и знаком, выключенный журнал её не пишет, а новый вид записи не растит версию схемы.

mod common;

use common::{TempDir, begin, enable, end, fast_config, read_lines, scene_start_for, service_in};
use frame_journal::record::{BaseRecord, BatteryCurrentRecord, ChargingState, CurrentSignConvention, PowerSource};
use frame_journal::{BeginOutcome, JournalService};
use serde_json::Value;

fn discharging(current_ua: i64) -> BatteryCurrentRecord {
    BatteryCurrentRecord {
        current_ua: Some(current_ua),
        discharge_sign: Some(CurrentSignConvention::NegativeWhenDischarging),
        voltage_mv: Some(4_011),
        battery_temp_dc: Some(312),
        charging: ChargingState::Discharging,
        power_source: PowerSource::Unplugged,
    }
}

fn emit(service: &JournalService, record: BatteryCurrentRecord) {
    service.sink().emit_base(|| BaseRecord::BatteryCurrent(record));
}

fn current_lines(path: &std::path::Path) -> Vec<Value> {
    read_lines(path)
        .into_iter()
        .filter(|line| line["k"] == "battery_current")
        .collect()
}

#[test]
fn battery_current_reaches_the_video_journal_with_exact_numbers_and_sign() {
    let temp = TempDir::new("battery-current-video");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let path = begin(&service, "clip.mov");

    emit(&service, discharging(-482_000));
    emit(&service, discharging(-515_000));
    emit(
        &service,
        BatteryCurrentRecord {
            current_ua: None,
            discharge_sign: None,
            voltage_mv: None,
            battery_temp_dc: None,
            charging: ChargingState::Unknown,
            power_source: PowerSource::Unknown,
        },
    );
    end(&service);

    let lines = current_lines(&path);
    assert_eq!(lines.len(), 3, "три показания — три строки: {lines:?}");
    assert_eq!(lines[0]["current_ua"], -482_000, "знак вендора сохранён как есть");
    assert_eq!(lines[0]["discharge_sign"], "negative_when_discharging");
    assert_eq!(lines[0]["voltage_mv"], 4_011);
    assert_eq!(lines[0]["battery_temp_dc"], 312);
    assert_eq!(lines[0]["charging"], "discharging");
    assert_eq!(lines[0]["power_source"], "unplugged");
    assert_eq!(lines[1]["current_ua"], -515_000);
    assert!(
        lines[2].get("current_ua").is_none() && lines[2].get("voltage_mv").is_none(),
        "платформа ничего не дала — полей нет, а не нули: {}",
        lines[2]
    );
    let times: Vec<i64> = lines.iter().map(|line| line["t"].as_i64().unwrap()).collect();
    assert!(
        times.windows(2).all(|pair| pair[0] <= pair[1]) && times[0] > 0,
        "метки времени поставил поток записи и они не убывают: {times:?}"
    );
    let footer = read_lines(&path).pop().unwrap();
    assert_eq!(footer["k"], "footer");
    assert_eq!(footer["records_lost"], 0);
}

#[test]
fn battery_current_reaches_the_scene_journal() {
    let temp = TempDir::new("battery-current-scene");
    let service = service_in(&temp.path().join("flight-recorder"), fast_config());
    enable(&service);
    let scene_directory = temp.path().join("scene-1");
    std::fs::create_dir_all(&scene_directory).unwrap();
    let path = match service.begin_scene_recording(scene_start_for(&scene_directory, "scene-1")) {
        BeginOutcome::Started { path } => path,
        other => panic!("begin_scene_recording: {other:?}"),
    };

    emit(&service, discharging(-640_000));
    end(&service);

    let lines = current_lines(&path);
    assert_eq!(lines.len(), 1, "в журнале сцены ток лежит рядом с остальным: {lines:?}");
    assert_eq!(lines[0]["current_ua"], -640_000);
}

#[test]
fn a_disabled_journal_does_not_build_the_record_at_all() {
    let temp = TempDir::new("battery-current-off");
    let service = service_in(temp.path(), fast_config());
    let mut built = false;
    service.sink().emit_base(|| {
        built = true;
        BaseRecord::BatteryCurrent(discharging(-1))
    });
    assert!(!built, "журнал выключен — запись даже не собирается");
}

#[test]
fn battery_current_does_not_change_the_schema_version() {
    let temp = TempDir::new("battery-current-schema");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let path = begin(&service, "clip.mov");
    emit(&service, discharging(-1));
    end(&service);

    assert_eq!(
        read_lines(&path)[0]["schema"],
        3,
        "новый вид записи версию схемы не растит: она осталась текущей"
    );
}
