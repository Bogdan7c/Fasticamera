//! Бинарь `raw-series-check`: JSON в stdout и коды выхода 0 / 1 / 2 — на них опирается скрипт переноса.

// В тестах падение (`expect`) и есть способ сообщить о провале, в том числе во вспомогательных функциях.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::process::Command;

use common::*;
use raw_series::{CameraLostFrames, ClosingFacts, SeriesTermination, SeriesWriter};

fn run_check(directory: &std::path::Path) -> (i32, serde_json::Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_raw-series-check"))
        .arg(directory)
        .output()
        .expect("запустить raw-series-check");
    let json = serde_json::from_slice(&output.stdout).expect("stdout — JSON");
    (output.status.code().expect("код выхода"), json)
}

fn write_clean_series(directory: &std::path::Path) {
    let mut writer = SeriesWriter::create(directory, default_start("bin")).expect("создать");
    for sequence in 0..3u64 {
        writer
            .write_frame(header_for(sequence), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .append_gyro(&gyro_stream(
            FIRST_TIMESTAMP_NANOS - 20_000_000,
            FIRST_TIMESTAMP_NANOS + 100_000_000,
        ))
        .expect("гиро");
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: CameraLostFrames::Counted(0),
        })
        .expect("закрыть");
}

#[test]
fn usable_series_exits_zero_with_a_json_report() {
    let dir = TestDir::new("bin-ok");
    write_clean_series(&dir.series_dir());
    let (code, json) = run_check(&dir.series_dir());
    assert_eq!(code, 0);
    assert_eq!(json["frames_written"], 3);
    assert_eq!(json["problems"], serde_json::json!([]));
    assert_eq!(json["completion"]["outcome"]["state"], "completed");
}

#[test]
fn series_with_problems_exits_one() {
    let dir = TestDir::new("bin-bad");
    write_clean_series(&dir.series_dir());
    let frames_path = dir.series_dir().join("frames.bin");
    let mut bytes = fs::read(&frames_path).expect("frames.bin");
    bytes[3] ^= 0xFF;
    fs::write(&frames_path, bytes).expect("записать");
    let (code, json) = run_check(&dir.series_dir());
    assert_eq!(code, 1);
    assert_eq!(json["problems"][0]["problem"], "crc_mismatch");
}

#[test]
fn unreadable_series_exits_two_with_an_error_message() {
    let dir = TestDir::new("bin-missing");
    let (code, json) = run_check(&dir.path().join("nothing-here"));
    assert_eq!(code, 2);
    assert!(json["error"].as_str().expect("текст ошибки").contains("series.json"));
}
