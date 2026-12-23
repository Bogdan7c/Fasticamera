//! Повтор состояния обработки в журнале «чёрного ящика» (flight-recorder 04, пакет F3, решение FR36) на настоящем
//! `VulkanDisplayBackend` (RADV, headless).
//!
//! Проблема: `processing_params` пишется только при изменении, а файл журнала начинается с предыстории в пару секунд.
//! Камера, открывшая поток раньше, давала файл БЕЗ единой записи об обработке. Теперь камера сама повторяет полное
//! состояние на первом обработанном кадре каждого нового файла и после включения слоя.
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * поток идёт дольше окна предыстории, запись начинается позже, ничего не менялось — в файле РОВНО одна запись
//!   `processing_params` с причиной `journal_file_start`, на первом кадре после начала файла, `changed == []`;
//! * значения повтора равны значениям ПОСЛЕДНЕГО пересчёта (а не первого), второй файл получает свой повтор;
//! * включение слоя при работающей камере даёт одну запись `layer_enabled`;
//! * повторы не меняют счётчик `params_resolved` (журнал только наблюдает);
//! * то же на видеоцепочке (продуктовый путь), с продуктовым набором стадий.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod flight_summary_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::time::Duration;

use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::{Geometry, Scene, SummaryStand, bench_config};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, LayerSet};
use look_contract::ToneBaseModel;
use render_loop::backend::DisplayBackend as _;
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderCommandOutcome};
use serde_json::Value;
use viewfinder_rig::MANUAL_KELVIN;
use vulkan_support::held_white;

/// Окно предыстории стенда: короткое, чтобы тесту не ждать секунды; пауза «больше окна» — [`past_the_prehistory`].
const PREHISTORY_MS: u64 = 100;
/// Длинное окно предыстории для теста, где запись слоя должна дожить до начала файла.
const LONG_PREHISTORY_MS: u64 = 60_000;

fn processing_layer_on() -> JournalDesired {
    JournalDesired::enabled(LayerSet::empty().with(JournalLayer::ProcessingZoom))
}

/// Журнал включён, файла записи ещё нет (поток камеры уже может идти). `prehistory_ms` — окно предыстории: короткое
/// ([`PREHISTORY_MS`]) нужно тестам «файл начат позже окна»; тесту, которому запись должна пережить несколько кадров до
/// начала файла, окно дают длинное (медленная машина не должна обрезать её раньше срока).
fn idle_probe(label: &str, desired: JournalDesired, prehistory_ms: u64) -> JournalProbe {
    JournalProbe::idle_with(
        label,
        desired,
        JournalConfig {
            processing_queue_capacity: 4096,
            prehistory_ms,
            ..JournalProbe::quick_config()
        },
    )
}

/// Пауза дольше окна предыстории: всё, что камера записала до неё, в следующий файл уже не попадёт.
fn past_the_prehistory() {
    std::thread::sleep(Duration::from_millis(4 * PREHISTORY_MS));
}

fn mid_grey() -> viewfinder_rig::CellValues {
    viewfinder_rig::CellValues {
        red: 300,
        green: 300,
        blue: 300,
    }
}

fn causes_of(file: &JournalFile) -> Vec<(u64, &str)> {
    file.of_kind("processing_params")
        .iter()
        .map(|record| {
            (
                record["seq"].as_u64().expect("seq"),
                record["cause"].as_str().expect("cause"),
            )
        })
        .collect()
}

/// Значения записи без метки времени, кадра, причины и списка изменений: то, что обязано совпасть у повтора и пересчёта.
fn values_of(record: &Value) -> Value {
    let mut values = record.clone();
    for field in ["t", "n", "seq", "sensor_ns", "cause", "changed"] {
        values.as_object_mut().expect("запись — объект").remove(field);
    }
    values
}

/// Поток идёт дольше окна предыстории, ничего не меняется, запись начинается позже: файл всё равно говорит, какая
/// обработка в силе. Второй файл — свой повтор; значения повтора — последнего пересчёта.
#[test]
fn a_file_opened_long_after_the_stream_started_gets_one_repeat_with_the_values_of_the_last_resolve() {
    const WARMUP: usize = 4;
    const IN_FILE: usize = 4;
    let mut probe = idle_probe(
        "flight-processing-repeat-viewfinder",
        processing_layer_on(),
        PREHISTORY_MS,
    );
    let Some(mut bench) =
        viewfinder_rig::ViewfinderBench::start_with_journal(&bench_config(), mid_grey(), 8 * IN_FILE, probe.sink())
    else {
        return;
    };
    for _ in 0..WARMUP {
        bench.show_next_frame();
    }
    past_the_prehistory();

    probe.begin_recording();
    for _ in 0..IN_FILE {
        bench.show_next_frame();
    }
    // Пересчёт параметров посреди первого файла: другая основа тона.
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetToneBase(ToneBaseModel::Aces)),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..IN_FILE {
        bench.show_next_frame();
    }
    let first_file = probe.finish_current_file();

    // Между файлами камера продолжает идти; потом второй файл, снова позже окна предыстории.
    for _ in 0..IN_FILE {
        bench.show_next_frame();
    }
    past_the_prehistory();
    probe.begin_recording();
    for _ in 0..IN_FILE {
        bench.show_next_frame();
    }
    let second_file = probe.finish_current_file();
    let params_resolved = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .counters
        .params_resolved;
    bench.finish();

    // Первый файл: повтор на ПЕРВОМ кадре файла (не раньше: кадры до начала файла в него не попали), затем пересчёт.
    assert_eq!(
        causes_of(&first_file),
        vec![
            (WARMUP as u64, "journal_file_start"),
            ((WARMUP + IN_FILE) as u64, "resolved")
        ],
        "{:?}",
        first_file.of_kind("processing_params")
    );
    let first_records = first_file.of_kind("processing_params");
    assert_eq!(first_records[0]["changed"], serde_json::json!([]));
    assert_eq!(first_records[1]["changed"], serde_json::json!(["tone_base"]));
    assert_ne!(
        first_records[0]["tone_base"], first_records[1]["tone_base"],
        "пересчёт поменял основу тона: повтор до него и пересчёт различимы"
    );

    // Второй файл: один повтор на первом кадре файла, значения — последнего пересчёта (основа тона новая).
    assert_eq!(
        causes_of(&second_file),
        vec![((WARMUP + 2 * IN_FILE + IN_FILE) as u64, "journal_file_start")],
        "{:?}",
        second_file.of_kind("processing_params")
    );
    let second_records = second_file.of_kind("processing_params");
    assert_eq!(second_records[0]["changed"], serde_json::json!([]));
    assert_eq!(values_of(second_records[0]), values_of(first_records[1]));

    // Цвет экрана (вход порта, sim-11) называет КАЖДЫЙ файл на своём первом обработанном кадре; это запись основы.
    for (file, first_frame) in [(&first_file, WARMUP), (&second_file, WARMUP + 3 * IN_FILE)] {
        let colors: Vec<(u64, &str, &str)> = file
            .of_kind("screen_color")
            .iter()
            .map(|record| {
                (
                    record["seq"].as_u64().expect("seq"),
                    record["cause"].as_str().expect("cause"),
                    record["color_space"].as_str().expect("color_space"),
                )
            })
            .collect();
        assert_eq!(colors, vec![(first_frame as u64, "journal_file_start", "srgb")]);
    }

    // Повторы журнал-наблюдатель: пересчётов ровно два (первый кадр потока и смена основы тона), повторы не прибавили.
    assert_eq!(params_resolved, 2);
    assert_eq!(first_file.records_lost + second_file.records_lost, 0);
}

/// Слой включили при работающей камере: ровно одна запись `layer_enabled` на первом кадре с включённым слоем;
/// записи не пишутся, пока слой выключен; файл потом получает свой повтор.
#[test]
fn turning_the_layer_on_while_the_camera_runs_gives_one_layer_enabled_record() {
    const BEFORE: usize = 3;
    const AFTER: usize = 3;
    let mut probe = idle_probe(
        "flight-processing-repeat-layer",
        JournalDesired::enabled(LayerSet::empty()),
        LONG_PREHISTORY_MS,
    );
    let Some(mut bench) =
        viewfinder_rig::ViewfinderBench::start_with_journal(&bench_config(), mid_grey(), 4 * BEFORE, probe.sink())
    else {
        return;
    };
    for _ in 0..BEFORE {
        bench.show_next_frame();
    }
    // Слой включили в настройках (вне записи действует сразу).
    probe.set_desired(processing_layer_on());
    for _ in 0..AFTER {
        bench.show_next_frame();
    }
    probe.begin_recording();
    bench.show_next_frame();
    let file = probe.finish_current_file();
    let params_resolved = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .counters
        .params_resolved;
    bench.finish();

    assert_eq!(
        causes_of(&file),
        vec![
            (BEFORE as u64, "layer_enabled"),
            ((BEFORE + AFTER) as u64, "journal_file_start")
        ],
        "{:?}",
        file.of_kind("processing_params")
    );
    let records = file.of_kind("processing_params");
    assert_eq!(records[0]["changed"], serde_json::json!([]));
    assert_eq!(
        values_of(records[0]),
        values_of(records[1]),
        "оба повтора несут одно состояние"
    );
    assert_eq!(
        params_resolved, 1,
        "повторы пересчётом параметров не считаются: только первый кадр потока"
    );
}

/// Видеоцепочка (продуктовый путь): тот же повтор на первом обработанном кадре файла, набор стадий — применённый.
#[test]
fn the_video_chain_repeats_its_state_on_the_first_frame_of_a_late_file() {
    let mut probe = idle_probe("flight-processing-repeat-chain", processing_layer_on(), PREHISTORY_MS);
    let Some(mut stand) = SummaryStand::start_with_white(
        probe.sink(),
        vec![Scene::flat(mid_grey())],
        |_| 0,
        Geometry::DEFAULT,
        bench_config(),
        held_white(MANUAL_KELVIN),
    ) else {
        return;
    };
    stand.deliver_frames(6);
    stand.wake_until_idle();
    past_the_prehistory();
    probe.begin_recording();
    stand.deliver_frames(6);
    stand.wake_until_idle();
    // Счётчик читается до снятия стенда: после `finish` бэкенда нет.
    let params_resolved = stand
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .counters
        .params_resolved;
    stand.finish();
    let file = probe.finish_current_file();

    let records = file.of_kind("processing_params");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["cause"], "journal_file_start");
    assert_eq!(records[0]["changed"], serde_json::json!([]));
    assert!(
        records[0]["seq"].as_u64().expect("seq") >= 6,
        "повтор — на кадре, обработанном ПОСЛЕ начала файла: {}",
        records[0]
    );
    assert_eq!(
        records[0]["stages"],
        serde_json::json!([
            "levels",
            "white_balance",
            "demosaic",
            "color",
            "gamut_compression",
            "tone",
            "look_color",
            "output_gamut_compression",
            "oetf",
            "awb_statistics"
        ])
    );
    assert_eq!(
        params_resolved, 1,
        "повтор пересчётом параметров не считается: только первый кадр потока"
    );
}
