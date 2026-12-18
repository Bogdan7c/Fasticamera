//! Жизнь идущей сцены: потеря кадра кончает сцену, пауза, повторный старт, готовность кнопки и очистка каталога.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use camera_screen::{RawSceneEndReason, RawSceneReadiness};
use fasticamera::scene_recording::{SceneCatalog, StartRefusal, StreamAvailability, useful_capacity_us};
use raw_series::scene::{SceneCompletion, SceneEnding, SceneReader, SceneStream, verify_scene};
use video_contract::RecordingState;

use super::common::test_config;
use super::scene_fakes::{scenes_root, wait_until};
use super::scene_parts::Harness;

#[test]
fn a_frame_the_recorder_cannot_read_ends_the_scene_by_itself_with_the_named_reason() {
    let mut harness = Harness::new("loss");
    harness.start_ok();
    let (_, boundary) = harness.render.last_boundary();
    harness.record_until_useful();
    // Камера начинает отдавать кадры, которые порт чтения буфера прочитать не может (FR69: первая потеря кончает сцену).
    let next = harness.camera.offered.load(Ordering::SeqCst);
    {
        let mut failing = harness.camera.failing_sequences.lock().unwrap();
        failing.extend(next..next + 200);
    }
    let mut ended = None;
    wait_until("сцену кончил рекордер", || {
        ended = harness.service.poll();
        ended.is_some()
    });
    let end = ended.expect("конец сцены");
    assert_eq!(end.reason, RawSceneEndReason::RecorderLost);
    assert!(
        !harness.service.is_active(),
        "после потери сцена закрыта и служба свободна"
    );
    assert!(harness.streams.has_consumer());
    assert_eq!(
        harness.copy.history().last(),
        Some(&camera_android::FullResultCopyMode::Off)
    );
    let directory = &harness.scene_directories()[0];
    let reader = SceneReader::open(directory).expect("читается");
    assert!(
        matches!(
            reader.completion(),
            SceneCompletion::Ended {
                ending: SceneEnding::RecorderLost { .. }
            }
        ),
        "{:?}",
        reader.completion()
    );
    // Всё записанное до потери цело.
    assert!(reader.frame_count(SceneStream::Main).expect("кадры") >= 1);
    assert!(boundary <= next);
    assert!(verify_scene(directory).expect("проверяется").is_usable());
    harness.stop_camera();
}

#[test]
fn pause_freezes_the_timer_and_resume_continues_the_same_scene() {
    let mut harness = Harness::new("pause");
    harness.start_ok();
    harness.record_until_useful();
    harness.service.pause().expect("пауза");
    assert_eq!(harness.service.state(), RecordingState::Paused);
    let frozen = harness.service.elapsed_us(Instant::now());
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        harness.service.elapsed_us(Instant::now()),
        frozen,
        "таймер на паузе стоит"
    );
    // Повторная пауза — отказ с причиной, состояние не меняется.
    assert!(harness.service.pause().is_err());
    assert_eq!(harness.service.state(), RecordingState::Paused);
    harness.service.resume().expect("продолжение");
    assert_eq!(harness.service.state(), RecordingState::Recording);
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        harness.service.elapsed_us(Instant::now()) > frozen,
        "после продолжения таймер идёт"
    );
    let end = harness.stop_by_user();
    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    let directory = &harness.scene_directories()[0];
    assert!(verify_scene(directory).expect("проверяется").is_usable());
    harness.stop_camera();
}

#[test]
fn second_start_while_running_is_refused_and_does_not_disturb_the_scene() {
    let mut harness = Harness::new("twice");
    harness.start_ok();
    let boundaries_before = harness.render.boundaries.lock().unwrap().len();
    let refusal = harness.start().expect_err("вторая сцена не начинается");
    assert!(matches!(refusal, StartRefusal::AlreadyRunning), "{refusal}");
    assert!(harness.service.is_active(), "первая сцена продолжает идти");
    assert_eq!(
        harness.render.boundaries.lock().unwrap().len(),
        boundaries_before,
        "рендеру второй границы не слали"
    );
    assert_eq!(harness.scene_directories().len(), 1);
    harness.record_until_useful();
    assert_eq!(harness.stop_by_user().reason, RawSceneEndReason::Stopped);
    harness.stop_camera();
}

#[test]
fn stop_without_a_scene_is_nothing() {
    let mut harness = Harness::new("idle-stop");
    assert!(harness.service.stop(raw_series_recorder::StopReason::ByUser).is_none());
    assert!(harness.service.poll().is_none());
    assert_eq!(harness.service.state(), RecordingState::Idle);
    assert!(harness.service.facts().is_none());
    assert_eq!(harness.service.elapsed_us(Instant::now()), 0);
    harness.stop_camera();
}

#[test]
fn readiness_promises_the_capacity_the_recorder_formula_gives() {
    let mut harness = Harness::new("readiness");
    let budget = fasticamera::scene_recording::FrameBudget {
        bytes_per_frame: super::common::BUFFER_BYTES as u64,
        frames_per_second: 60,
    };
    let free = harness.free_space.load(Ordering::SeqCst);
    let expected = useful_capacity_us(&test_config(), Some(free), &[budget]).expect("ёмкость известна");
    assert!(expected > 0);
    assert_eq!(
        harness.service.readiness(Instant::now()),
        RawSceneReadiness::Armed {
            useful_capacity_us: expected
        }
    );
    harness.stop_camera();
}

#[test]
fn readiness_is_not_armed_without_a_ready_stream_or_without_known_free_space() {
    let mut harness = Harness::new("readiness-off");
    *harness.streams.availability.lock().unwrap() = StreamAvailability::NoStream;
    assert_eq!(harness.service.readiness(Instant::now()), RawSceneReadiness::NotArmed);
    *harness.streams.availability.lock().unwrap() = StreamAvailability::Ready;
    harness.service.invalidate_readiness();
    harness
        .free_space
        .store(super::common::FREE_SPACE_UNMEASURABLE, Ordering::SeqCst);
    assert_eq!(
        harness.service.readiness(Instant::now()),
        RawSceneReadiness::NotArmed,
        "места не измерили — сцену не обещаем"
    );
    harness.stop_camera();
}

#[test]
fn readiness_stays_armed_while_the_scene_runs() {
    let mut harness = Harness::new("readiness-running");
    assert!(harness.service.readiness(Instant::now()).is_armed());
    harness.start_ok();
    assert!(
        harness.service.readiness(Instant::now()).is_armed(),
        "идущая сцена не «сбрасывает» готовность: экран по ней знает, что запись — сцена"
    );
    harness.stop_by_user();
    harness.stop_camera();
}

#[test]
fn clear_removes_closed_scenes_keeps_the_running_one_and_never_touches_unfinished_ones() {
    let mut harness = Harness::new("clear");
    // Две закрытые сцены.
    for _ in 0..2 {
        harness.start_ok();
        harness.record_until_useful();
        harness.stop_by_user();
    }
    // Третья идёт. Для неё есть пометка «идёт» в каталоге.
    harness.start_ok();
    harness.record_until_useful();
    assert_eq!(harness.scene_directories().len(), 3);
    // Оборванная сцена (на диске манифест без итога) и чужой каталог, который сценой не читается.
    let stranger = scenes_root(harness.root.path()).join("not-a-scene");
    std::fs::create_dir_all(&stranger).expect("чужой каталог");
    std::fs::write(stranger.join("note.txt"), b"keep me").expect("файл");

    let outcome = harness.catalog.cleaner().clear_closed();
    assert_eq!(outcome.removed_scenes, 2, "{outcome:?}");
    assert!(outcome.removed_bytes > 0, "{outcome:?}");
    assert!(outcome.kept_active_scene, "{outcome:?}");
    assert!(stranger.join("note.txt").exists(), "нечитаемый каталог не тронут");
    let remaining = harness.scene_directories();
    assert_eq!(
        remaining.len(),
        2,
        "осталась идущая сцена и чужой каталог: {remaining:?}"
    );

    // Идущая сцена жива и закрывается целой.
    let end = harness.stop_by_user();
    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    let running_directory = remaining
        .iter()
        .find(|path| path.file_name().is_some_and(|name| name != "not-a-scene"))
        .expect("каталог идущей сцены");
    assert!(verify_scene(running_directory).expect("проверяется").is_usable());

    // Прерванную сцену (процесс убит: манифеста с итогом нет) очистка НИКОГДА не удаляет, даже если не знает о ней:
    // второй каталог-учёт (как после перезапуска приложения) не видит пометки, но итога в манифесте нет.
    harness.start_ok();
    harness.record_until_useful();
    let after_restart = SceneCatalog::new(scenes_root(harness.root.path()));
    let outcome = after_restart.cleaner().clear_closed();
    assert!(
        outcome.kept_unfinished >= 1,
        "идущая без метки сцена считается оборванной: {outcome:?}"
    );
    // Закрытая прежняя сцена (третья) после «перезапуска» удалена законно: у неё есть итог. Идущая четвёртая без
    // итога осталась, чужой каталог тоже.
    let remaining = harness.scene_directories();
    assert_eq!(remaining.len(), 2, "{remaining:?}");
    assert!(
        remaining
            .iter()
            .any(|path| path.file_name().is_some_and(|name| name == "not-a-scene"))
    );
    assert!(
        remaining
            .iter()
            .any(|path| path.file_name().is_some_and(|name| name != "not-a-scene"))
    );
    harness.stop_by_user();
    harness.stop_camera();
}
