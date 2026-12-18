//! Подготовка сцены: каждый отказ назван, камера после него свободна, и следующую сцену на том же потоке
//! можно снять (обычный путь пользователя: сцена за сценой).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use common::*;
use raw_series::DurableWrite;
use raw_series::scene::{SceneEnding, SceneStream};
use raw_series_recorder::{FramesStoragePort, PrepareRefusal, StopReason};

/// Накопитель, который не открывает файл кадров.
struct UnopenableStorage;

impl FramesStoragePort for UnopenableStorage {
    fn open_frames_sink(&self, _path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
        Err(io::Error::other("подставной накопитель не открылся"))
    }
}

fn quick_first_frame_config() -> raw_series_recorder::SceneRecorderConfig {
    let mut config = test_config();
    config.first_frame_timeout_ms = 150;
    config
}

fn refusal_of(result: Result<SceneRun, PrepareRefusal>) -> PrepareRefusal {
    match result {
        Ok(_) => panic!("ждали отказ подготовки"),
        Err(refusal) => refusal,
    }
}

/// После отказа камеры свободны, а сцену на тех же потоках можно подготовить и записать.
fn assert_cameras_free_and_reusable(rig: &SceneRig, next_scene: &str) {
    let queue_depth = rig.config.queue_depth.get() as u64;
    rig.main.assert_free_of_recorder(queue_depth + 2);
    if let Some(secondary) = &rig.secondary {
        secondary.assert_free_of_recorder(queue_depth + 2);
    }
    let run = rig.prepare_ok(next_scene);
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();
    finished.assert_verifies();
    let mut reader = finished.reader();
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (boundary.0..boundary.0 + 3).collect::<Vec<_>>(),
        "сцена после отказа записана целиком"
    );
}

#[test]
fn a_silent_camera_refuses_the_start_by_name_and_is_released() {
    let rig = SceneRig::with_options(
        "silent-main",
        RigOptions {
            config: quick_first_frame_config(),
            ..RigOptions::default()
        },
    );
    let setup = SceneSetup {
        silent_streams: vec![SceneStream::Main],
        ..SceneSetup::default()
    };

    let refusal = refusal_of(rig.prepare("scene-silent", setup));

    assert_eq!(
        refusal,
        PrepareRefusal::NoFrameFromCamera {
            stream: SceneStream::Main,
            waited_ms: 150
        }
    );
    assert_cameras_free_and_reusable(&rig, "scene-after-silent");
}

#[test]
fn a_silent_secondary_camera_releases_the_main_camera_that_was_already_probed() {
    let rig = SceneRig::with_options(
        "silent-secondary",
        RigOptions {
            config: quick_first_frame_config(),
            with_secondary_camera: true,
            ..RigOptions::default()
        },
    );
    let setup = SceneSetup {
        silent_streams: vec![SceneStream::Secondary],
        ..SceneSetup::default()
    };

    let refusal = refusal_of(rig.prepare("scene-silent-second", setup));

    assert!(
        matches!(
            refusal,
            PrepareRefusal::NoFrameFromCamera {
                stream: SceneStream::Secondary,
                ..
            }
        ),
        "{refusal:?}"
    );
    assert_cameras_free_and_reusable(&rig, "scene-after-silent-second");
}

#[test]
fn an_unmeasurable_disk_refuses_the_start_instead_of_guessing() {
    let rig = SceneRig::new("space-unknown");
    rig.free_space.store(FREE_SPACE_UNMEASURABLE, Ordering::SeqCst);

    let refusal = refusal_of(rig.prepare("scene-space-unknown", SceneSetup::default()));

    assert!(
        matches!(refusal, PrepareRefusal::FreeSpaceUnknown { .. }),
        "{refusal:?}"
    );
    rig.free_space.store(10 * 1024 * 1024 * 1024, Ordering::SeqCst);
    assert_cameras_free_and_reusable(&rig, "scene-after-space-unknown");
}

#[test]
fn a_camera_without_a_description_refuses_the_start_naming_the_camera() {
    let rig = SceneRig::new("no-description");
    rig.descriptions
        .refused_cameras
        .lock()
        .unwrap()
        .insert(MAIN_CAMERA.to_owned());

    let refusal = refusal_of(rig.prepare("scene-no-description", SceneSetup::default()));

    let PrepareRefusal::CameraDescriptionUnavailable { camera, .. } = refusal else {
        panic!("ждали отказ описания камеры: {refusal:?}");
    };
    assert_eq!(camera, MAIN_CAMERA);
    rig.descriptions.refused_cameras.lock().unwrap().clear();
    assert_cameras_free_and_reusable(&rig, "scene-after-no-description");
}

#[test]
fn a_request_without_the_main_stream_or_with_it_twice_is_refused_before_any_io() {
    let rig = SceneRig::with_options(
        "bad-layout",
        RigOptions {
            with_secondary_camera: true,
            ..RigOptions::default()
        },
    );

    let without_main = refusal_of(rig.prepare(
        "scene-no-main",
        SceneSetup {
            stream_layout: StreamLayout::WithoutMain,
            ..SceneSetup::default()
        },
    ));
    let main_twice = refusal_of(rig.prepare(
        "scene-main-twice",
        SceneSetup {
            stream_layout: StreamLayout::MainTwice,
            ..SceneSetup::default()
        },
    ));

    assert_eq!(without_main, PrepareRefusal::NoMainStream);
    assert_eq!(
        main_twice,
        PrepareRefusal::DuplicateStream {
            stream: SceneStream::Main
        }
    );
    assert_cameras_free_and_reusable(&rig, "scene-after-bad-layout");
}

#[test]
fn a_disk_that_cannot_open_the_frames_file_refuses_the_start() {
    let rig = SceneRig::with_options(
        "unopenable",
        RigOptions {
            storage: std::sync::Arc::new(UnopenableStorage),
            ..RigOptions::default()
        },
    );

    let refusal = refusal_of(rig.prepare("scene-unopenable", SceneSetup::default()));

    let PrepareRefusal::Storage { message } = refusal else {
        panic!("ждали отказ накопителя: {refusal:?}");
    };
    assert!(message.contains("не открылся"), "{message}");
    let queue_depth = rig.config.queue_depth.get() as u64;
    rig.main.assert_free_of_recorder(queue_depth + 2);
}

#[test]
fn scenes_follow_one_another_on_the_same_camera_after_finish_drop_and_self_ending() {
    let rig = SceneRig::new("scene-after-scene");

    // 1. Сцена закрыта штатно.
    let first = rig.prepare_ok("scene-1");
    let first_boundary = rig.start_recording(&first, 1);
    rig.main.offer_settled(1 + 3);
    let first_finished = rig.stop_and_finish(first, StopReason::ByUser);
    rig.main
        .assert_free_of_recorder(rig.config.queue_depth.get() as u64 + 2);

    // 2. Следующая брошена без закрытия.
    let second = rig.prepare_ok("scene-2");
    rig.start_recording(&second, 1);
    rig.main.offer_settled(1 + 2);
    drop(second.scene);
    rig.main
        .assert_free_of_recorder(rig.config.queue_depth.get() as u64 + 2);

    // 3. Третья закончилась сама (сбой накопителя не нужен: потеря кадра камерой не конец, а порт чтения — да).
    let third = rig.prepare_ok("scene-3");
    let third_boundary = rig.start_recording(&third, 1);
    rig.main.failing_sequences.lock().unwrap().insert(third_boundary.0 + 1);
    rig.main.offer_settled(1 + 3);
    let third_ending = rig.wait_for_self_ending(&third);
    let third_finished = rig.stop_and_finish(third, StopReason::ByUser);
    rig.main.failing_sequences.lock().unwrap().clear();
    rig.main
        .assert_free_of_recorder(rig.config.queue_depth.get() as u64 + 2);

    // 4. И четвёртая снимается как ни в чём не бывало.
    let fourth = rig.prepare_ok("scene-4");
    let fourth_boundary = rig.start_recording(&fourth, 1);
    rig.main.offer_settled(1 + 4);
    let fourth_finished = rig.stop_and_finish(fourth, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(first_finished.ending, SceneEnding::Stopped);
    assert!(
        matches!(third_ending, SceneEnding::RecorderLost { .. }),
        "{third_ending:?}"
    );
    assert_eq!(third_finished.ending, third_ending);
    for finished in [&first_finished, &fourth_finished] {
        finished.assert_verifies();
    }
    let mut first_reader = first_finished.reader();
    let mut fourth_reader = fourth_finished.reader();
    assert_eq!(
        recorded_sequences(&mut first_reader, SceneStream::Main),
        (first_boundary.0..first_boundary.0 + 3).collect::<Vec<_>>()
    );
    assert_eq!(
        recorded_sequences(&mut fourth_reader, SceneStream::Main),
        (fourth_boundary.0..fourth_boundary.0 + 4).collect::<Vec<_>>()
    );
    // Журнал каждой сцены — свой: в чужой сцене нет событий соседней.
    let started_first = events_named(&first_finished.journal_lines, "scene_started");
    let started_fourth = events_named(&fourth_finished.journal_lines, "scene_started");
    assert_eq!(started_first[0]["first_sequence"], first_boundary.0);
    assert_eq!(started_fourth[0]["first_sequence"], fourth_boundary.0);
}
