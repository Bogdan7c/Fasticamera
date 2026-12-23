//! Длина разгона сцены вычисляется на старте (FR94): из частоты кадров потока и самой длинной памяти шумодава, а не
//! из числа в конфиге. Одно и то же значение попадает в манифест сцены, журнал, факты экрана и снимок настроек журнала.

use std::sync::atomic::Ordering;
use std::time::Instant;

use camera_screen::{RawScenePhase, RawSceneReadiness};
use fasticamera::scene_recording::{StartRefusal, WarmUpSection, useful_capacity_us};
use raw_series::scene::{SceneReader, SceneWarmUp};
use raw_series_recorder::SceneRecorderConfig;

use super::common::{BUFFER_BYTES, journal, test_config};
use super::scene_parts::Harness;

/// Правило владельца по умолчанию: минимум 1 с, запас 4 кадра.
fn owner_rule(section: &mut fasticamera::scene_recording::RawSceneSection) {
    section.warm_up = WarmUpSection {
        min_ms: 1_000,
        denoise_margin_frames: 4,
    };
}

/// Что видно после старта и немедленной остановки сцены: длина разгона в манифесте, в журнале, на экране.
struct Observed {
    manifest_ns: u64,
    journal_started_ns: u64,
    journal_settings: serde_json::Value,
    screen_remaining_us: u64,
}

/// Запускает сцену при заданных частоте кадров и пределе накопления шумодава, снимает показания и закрывает сцену.
fn start_and_observe(label: &str, frames_per_second: u32, memory_frames: u32) -> Observed {
    let mut harness = Harness::with(
        label,
        super::scene_parts::JournalMode::EnabledByRawSceneToggle,
        owner_rule,
    );
    harness
        .streams
        .frames_per_second
        .store(frames_per_second, Ordering::SeqCst);
    harness.denoise_memory.frames.store(memory_frames, Ordering::SeqCst);
    harness.start_ok();
    let facts = harness.service.facts().expect("факты идущей сцены");
    let RawScenePhase::WarmingUp { remaining_us } = facts.phase else {
        panic!("сразу после старта идёт разгон: {facts:?}");
    };
    harness.stop_by_user();

    let directories = harness.scene_directories();
    assert_eq!(directories.len(), 1, "{directories:?}");
    let reader = SceneReader::open(&directories[0]).expect("сцена читается");
    let SceneWarmUp::Recorded(record) = *reader.warm_up() else {
        panic!("разгон записан в манифест: {:?}", reader.warm_up());
    };
    let journal_path = reader
        .journal_path()
        .expect("читается")
        .expect("журнал привязан к сцене");
    let lines = journal::read_lines(&journal_path);
    let started = journal::events_named(&lines, "scene_started");
    assert_eq!(started.len(), 1, "одно событие старта сцены");
    let journal_started_ns = started[0]["warm_up_ns"].as_u64().expect("warm_up_ns в журнале");
    let header = lines.first().expect("заголовок журнала").clone();
    harness.stop_camera();
    Observed {
        manifest_ns: record.duration_nanos,
        journal_started_ns,
        journal_settings: header["settings"].clone(),
        screen_remaining_us: remaining_us,
    }
}

#[test]
fn at_60_fps_the_warm_up_is_the_one_second_minimum_everywhere() {
    let seen = start_and_observe("warm-up-60", 60, 24);

    // 28 кадров на 60 к/с = 467 мс < 1 с: причина — минимум.
    assert_eq!(seen.manifest_ns, 1_000_000_000, "манифест");
    assert_eq!(seen.journal_started_ns, 1_000_000_000, "scene_started.warm_up_ns");
    assert!(
        seen.screen_remaining_us <= 1_000_000 && seen.screen_remaining_us > 700_000,
        "экран отсчитывает от секунды: {}",
        seen.screen_remaining_us
    );
    let settings = &seen.journal_settings;
    assert_eq!(settings["warm_up_ms"], 1_000, "{settings}");
    assert_eq!(settings["warm_up_reason"], "minimum", "{settings}");
    assert_eq!(settings["warm_up_frame_rate_hz"], 60, "{settings}");
    assert_eq!(settings["warm_up_denoise_memory_frames"], 24, "{settings}");
    assert_eq!(settings["warm_up_min_ms"], 1_000, "{settings}");
    assert_eq!(settings["denoise_model_f_threshold"], 10.0, "{settings}");
    assert_eq!(settings["warm_up_denoise_margin_frames"], 4, "{settings}");
}

#[test]
fn at_24_fps_with_the_longest_denoise_memory_the_window_stretches_to_28_frames() {
    let seen = start_and_observe("warm-up-24", 24, 24);

    // (24 + 4) кадра × 1/24 с = 1166,67 мс, вверх до миллисекунды: 1167 мс.
    assert_eq!(seen.manifest_ns, 1_167_000_000, "манифест");
    assert_eq!(seen.journal_started_ns, 1_167_000_000, "scene_started.warm_up_ns");
    assert!(
        seen.screen_remaining_us <= 1_167_000 && seen.screen_remaining_us > 1_000_000,
        "экран отсчитывает от вычисленной длины, а не от минимума: {}",
        seen.screen_remaining_us
    );
    let settings = &seen.journal_settings;
    assert_eq!(settings["warm_up_ms"], 1_167, "{settings}");
    assert_eq!(settings["warm_up_reason"], "denoise_memory", "{settings}");
    assert_eq!(settings["warm_up_frame_rate_hz"], 24, "{settings}");
    assert_eq!(settings["warm_up_denoise_memory_frames"], 24, "{settings}");
}

#[test]
fn each_scene_computes_its_own_warm_up_from_the_stream_it_starts_on() {
    let mut harness = Harness::with(
        "warm-up-twice",
        super::scene_parts::JournalMode::EnabledByRawSceneToggle,
        owner_rule,
    );
    harness.denoise_memory.frames.store(24, Ordering::SeqCst);
    let mut recorded_nanos = Vec::new();
    for frames_per_second in [24, 60] {
        harness
            .streams
            .frames_per_second
            .store(frames_per_second, Ordering::SeqCst);
        harness.start_ok();
        harness.stop_by_user();
        let directories = harness.scene_directories();
        let reader = SceneReader::open(directories.last().expect("каталог сцены")).expect("сцена читается");
        let SceneWarmUp::Recorded(record) = *reader.warm_up() else {
            panic!("разгон записан: {:?}", reader.warm_up());
        };
        recorded_nanos.push(record.duration_nanos);
    }
    assert_eq!(
        recorded_nanos,
        [1_167_000_000, 1_000_000_000],
        "частота второй сцены не наследует разгон первой"
    );
    harness.stop_camera();
}

#[test]
fn readiness_counts_the_capacity_with_the_warm_up_the_scene_will_get() {
    let mut harness = Harness::with("warm-up-readiness", super::scene_parts::JournalMode::Off, owner_rule);
    harness.streams.frames_per_second.store(24, Ordering::SeqCst);
    harness.denoise_memory.frames.store(24, Ordering::SeqCst);
    let free = harness.free_space.load(Ordering::SeqCst);
    let budget = fasticamera::scene_recording::FrameBudget {
        bytes_per_frame: BUFFER_BYTES as u64,
        frames_per_second: 24,
    };
    let with_computed_warm_up = SceneRecorderConfig {
        warm_up_ms: 1_167,
        ..test_config()
    };
    let expected = useful_capacity_us(&with_computed_warm_up, Some(free), &[budget]).expect("ёмкость известна");
    let with_config_warm_up = useful_capacity_us(&test_config(), Some(free), &[budget]).expect("ёмкость известна");
    assert_ne!(expected, with_config_warm_up, "проверка различает разгоны");
    assert_eq!(
        harness.service.readiness(Instant::now()),
        RawSceneReadiness::Armed {
            useful_capacity_us: expected
        }
    );
    harness.stop_camera();
}

#[test]
fn a_stream_without_a_known_frame_rate_refuses_the_start_and_leaves_no_scene_behind() {
    let mut harness = Harness::with(
        "warm-up-no-rate",
        super::scene_parts::JournalMode::EnabledByRawSceneToggle,
        owner_rule,
    );
    // Нулевая частота в паспорте потока — не «очень медленно», а отказ с названной причиной.
    harness.streams.frames_per_second.store(0, Ordering::SeqCst);
    let refusal = harness.start().expect_err("без частоты разгон не вычислить");
    assert!(matches!(refusal, StartRefusal::WarmUp(_)), "{refusal:?}");
    assert!(!harness.service.is_active());
    assert!(harness.scene_directories().is_empty(), "каталог сцены не создан");
    assert_eq!(
        harness.service.readiness(Instant::now()),
        RawSceneReadiness::NotArmed,
        "кнопку на сцену не взводим, пока частота неизвестна"
    );
    harness.stop_camera();
}
