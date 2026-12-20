//! Смена камеры посреди видеозаписи со стабилизатором на настоящем бэкенде (RADV), настоящем потоке кадров и
//! настоящем журнале «чёрного ящика» (sim-04d). Стенд — `camera_switch_rig`.
//!
//! Что доказывается (каждый тест идёт и на перевороте, и на обмене с тёплой камерой):
//! * ключ потока стабилизатора (`stab_input.stream`) меняется ровно один раз на смену камеры, а не дважды;
//! * каждый кадр камеры между первым и последним шагом видео имеет судьбу: шаг видео, потерю или выброс с именем.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod camera_switch_rig;
mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use camera_switch_rig::{
    BACK_2, BACK_3, FRONT_1, FRONT_5, SwitchBench, frames_without_fate, keys_of, stream_key_changes, stream_keys,
};

/// Запись, на которой камера переворачивается «задняя → фронтальная → задняя».
fn flip_there_and_back() -> Option<flight_journal_rig::JournalFile> {
    let probe = SwitchBench::journal_probe("switch-flip");
    let mut stand = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_1])?;
    stand.start_recording();
    stand.ticks(16);
    stand.flip_to(FRONT_1, 12);
    stand.ticks(16);
    stand.flip_to(BACK_2, 12);
    stand.ticks(16);
    stand.stop_normally();
    Some(stand.finish(probe))
}

/// Запись, на которой показываемая камера обменивается с тёплой «2 → 3 → 2».
fn swap_there_and_back() -> Option<flight_journal_rig::JournalFile> {
    let probe = SwitchBench::journal_probe("switch-swap");
    let mut stand = SwitchBench::start(&probe, BACK_2, &[BACK_2, BACK_3])?;
    stand.start_recording();
    stand.ticks(16);
    stand.swap_with_warm(BACK_3);
    stand.ticks(16);
    stand.swap_with_warm(BACK_2);
    stand.ticks(16);
    stand.stop_normally();
    Some(stand.finish(probe))
}

#[test]
fn a_flip_there_and_back_changes_the_stabilizer_stream_key_once_per_camera_change() {
    let Some(file) = flip_there_and_back() else {
        return;
    };
    assert!(
        !keys_of(&file, "camera_frame").is_empty(),
        "поток кадров пишет camera_frame"
    );
    assert!(keys_of(&file, "stab_input").len() >= 40, "входы стабилизатора записаны");
    let keys = stream_keys(&file);
    assert_eq!(
        stream_key_changes(&file),
        2,
        "две смены камеры — два изменения ключа, а не четыре: {keys:?}"
    );
    let cameras: Vec<&str> = keys.iter().map(|(camera, _)| camera.as_str()).collect();
    assert_eq!(cameras, ["2", "1", "2"], "{keys:?}");
    let epochs: Vec<u64> = keys.iter().map(|(_, epoch)| *epoch).collect();
    assert!(
        epochs.windows(2).all(|pair| pair[0] < pair[1]),
        "эпоха приёма растёт и после возврата на ту же камеру не повторяет прежний ключ: {keys:?}"
    );
}

#[test]
fn a_swap_with_the_warm_camera_there_and_back_changes_the_stabilizer_stream_key_once_per_swap() {
    let Some(file) = swap_there_and_back() else {
        return;
    };
    assert!(keys_of(&file, "stab_input").len() >= 40, "входы стабилизатора записаны");
    let keys = stream_keys(&file);
    assert_eq!(
        stream_key_changes(&file),
        2,
        "два обмена — два изменения ключа: {keys:?}"
    );
    let cameras: Vec<&str> = keys.iter().map(|(camera, _)| camera.as_str()).collect();
    assert_eq!(cameras, ["2", "3", "2"], "{keys:?}");
}

#[test]
fn every_camera_frame_of_a_flip_has_a_step_a_loss_or_a_named_discard() {
    let Some(file) = flip_there_and_back() else {
        return;
    };
    let orphans = frames_without_fate(&file);
    assert!(orphans.is_empty(), "кадры без судьбы: {orphans:?}");
    assert!(
        !file.events("frame_discarded").is_empty(),
        "переворот выбрасывает кадры окна взгляда вперёд: они названы"
    );
    // Поток ушёл (холодный переворот): причина выброса — «поток закончился», ровно глубина окна на каждый из двух
    // переворотов. Ещё одно окно доживает до снятия взвода в конце теста: оно названо «путь закрыт».
    let discarded = file.events("frame_discarded");
    assert!(
        discarded
            .iter()
            .all(|record| record["place"] == "stabilizer_look_ahead"),
        "{discarded:?}"
    );
    let count_of = |cause: &str| discarded.iter().filter(|record| record["cause"] == cause).count();
    assert_eq!(
        count_of("stream_ended"),
        2 * live_orientation_rig::LOOK_AHEAD,
        "по глубине окна на каждый переворот: {discarded:?}"
    );
    assert_eq!(
        count_of("path_closed"),
        live_orientation_rig::LOOK_AHEAD,
        "окно, дожившее до снятия взвода: {discarded:?}"
    );
}

#[test]
fn every_camera_frame_of_a_swap_has_a_step_a_loss_or_a_named_discard() {
    let Some(file) = swap_there_and_back() else {
        return;
    };
    let orphans = frames_without_fate(&file);
    assert!(orphans.is_empty(), "кадры без судьбы: {orphans:?}");
}

/// Сторона камеры, записанная в `stab_input` по каждой камере записи: `[(камера, сторона)]` без повторов подряд.
fn recorded_facings(file: &flight_journal_rig::JournalFile) -> Vec<(String, String)> {
    let mut seen: Vec<(String, String)> = Vec::new();
    for record in file.of_kind("stab_input") {
        let pair = (
            record["stream"]["camera"].as_str().expect("camera").to_owned(),
            record["lens_facing"].as_str().expect("lens_facing").to_owned(),
        );
        if !seen.contains(&pair) {
            seen.push(pair);
        }
    }
    seen
}

#[test]
fn a_front_camera_whose_id_is_not_1_is_front_for_the_stabilizer_because_the_catalog_says_so() {
    let probe = SwitchBench::journal_probe("front-camera-5");
    let Some(mut stand) = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_5]) else {
        return;
    };
    stand.start_recording();
    stand.ticks(16);
    stand.flip_to(FRONT_5, 12);
    stand.ticks(16);
    stand.stop_normally();
    let file = stand.finish(probe);
    assert_eq!(
        recorded_facings(&file),
        vec![
            ("2".to_owned(), "back".to_owned()),
            ("5".to_owned(), "front".to_owned())
        ],
        "сторону камеры «5» решает каталог, а не литерал идентификатора"
    );
}
