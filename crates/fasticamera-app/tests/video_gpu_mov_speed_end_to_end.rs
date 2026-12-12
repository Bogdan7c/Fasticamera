//! Сквозной тест слоя «Speed & Encoder» на пути записи `.mov` нашим муксером (flight-recorder 02, пакет C):
//! настоящая видеоцепочка на GPU ПК → настоящий муксер на потоке `fasticamera-video-mux` → настоящий журнал →
//! настоящий `.mov` → инструмент на ПК (`reconcile`).
//!
//! Что доказывается (то, что легло в файл журнала, а не вызов функций):
//! 1. с включённым слоем у КАЖДОГО пакета файла есть ровно одна запись `muxer_write` с тем же `raw_pts_us`, что у
//!    `muxer_packet`; путь записи подписан `rust_mov`, ожидания замка нет, запись заняла ненулевое время;
//! 2. запись основы `muxer_packet` при этом та же, что без слоя: `reconcile` сводит журнал с файлом (код 0);
//! 3. с выключенным слоем `muxer_write` не появляется вовсе, а основа та же по числу и ключам.
//!
//! Нет GPU или внешних программ (`ffmpeg`, `ffprobe`, `python3`) — явная строка `SKIP` и выход.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

#[path = "../../render-loop/tests/support/mod.rs"]
mod support;
#[path = "../../render-loop/tests/video_path_rig/mod.rs"]
mod video_path_rig;
#[path = "../../render-loop/tests/viewfinder_rig/mod.rs"]
mod viewfinder_rig;
#[path = "../../render-loop/tests/vulkan_support/mod.rs"]
mod vulkan_support;

mod video_mov_support;

use frame_journal::{JournalLayer, LayerSet, SummaryGridSide};
use serde_json::Value;
use video_mov_support::hevc::ClipSize;
use video_mov_support::journal::JournalMode;
use video_mov_support::stand::{MovStand, ScreenLoad, StandSetup, StandVariant};
use video_mov_support::tool;

/// Кадров в записи: хватает на несколько кругов кольца слотов шагов.
const FRAMES: usize = 30;

fn read_journal_lines(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

/// Прогоняет запись `.mov` с набором слоёв `layers`; `None` — нет GPU или программ (уже напечатан `SKIP`).
fn record(label: &'static str, layers: LayerSet) -> Option<(Vec<Value>, tool::ToolRun)> {
    if let Some(reason) = tool::external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return None;
    }
    let variant = StandVariant {
        clip: ClipSize {
            width: 256,
            height: 144,
        },
        layers,
        grid_side: SummaryGridSide::DEFAULT,
    };
    let mut stand = MovStand::start_with(
        StandSetup {
            label,
            journal: JournalMode::Enabled,
            frames: FRAMES,
            screen: ScreenLoad::Idle,
        },
        variant,
    )?;
    for index in 0..FRAMES {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    let run = stand.finish_steady();
    let journal = run.journal.as_ref().expect("журнал включён: файл есть");
    assert_eq!(journal.records_lost, 0, "очередь журнала не переполнилась");
    let lines = read_journal_lines(&journal.path);
    let reconcile = tool::reconcile(&journal.path, &run.video_path, false);
    reconcile.print("reconcile");
    Some((lines, reconcile))
}

fn of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["k"] == kind).collect()
}

#[test]
fn every_packet_of_the_file_has_one_muxer_write_with_the_same_key_and_the_base_still_reconciles() {
    let Some((lines, reconcile)) = record("speed-on", LayerSet::empty().with(JournalLayer::SpeedEncoder)) else {
        return;
    };
    let packets = of_kind(&lines, "muxer_packet");
    let writes = of_kind(&lines, "muxer_write");
    assert_eq!(packets.len(), FRAMES, "в основе пакет на кадр");
    assert_eq!(writes.len(), FRAMES, "и по записи muxer_write на каждый пакет");
    for (packet, write) in packets.iter().zip(&writes) {
        assert_eq!(
            packet["raw_pts_us"], write["raw_pts_us"],
            "ключ связи: {packet} / {write}"
        );
        assert_eq!(write["backend"], "rust_mov");
        assert_eq!(write["track"], "video");
        assert_eq!(write["buffered_before_start"], false);
        assert!(
            write.get("lock_wait_ns").is_none(),
            "у пути Rust замка муксера нет: {write}"
        );
        assert!(
            write["write_ns"].as_u64().expect("длительность") > 0,
            "запись заняла время: {write}"
        );
    }
    let starts: Vec<u64> = writes
        .iter()
        .map(|write| write["write_start_ns"].as_u64().expect("начало записи"))
        .collect();
    assert!(
        starts.windows(2).all(|pair| pair[0] < pair[1]),
        "записи идут одна за другой на одном потоке: начала растут {starts:?}"
    );
    assert_eq!(
        reconcile.exit_code, 0,
        "слой не ломает сверку с файлом: {}",
        reconcile.stdout
    );
}

#[test]
fn with_the_layer_off_the_base_is_the_same_and_no_muxer_write_appears() {
    let Some((lines, reconcile)) = record("speed-off", LayerSet::empty()) else {
        return;
    };
    assert_eq!(
        of_kind(&lines, "muxer_packet").len(),
        FRAMES,
        "основа та же, что со слоем"
    );
    assert!(
        of_kind(&lines, "muxer_write").is_empty(),
        "слой выключен: записей слоя нет"
    );
    assert_eq!(reconcile.exit_code, 0, "{}", reconcile.stdout);
}
