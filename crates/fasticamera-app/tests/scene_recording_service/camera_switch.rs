//! Смена камеры посреди сцены глазами службы: поток кончается, и лишь потом начинается новый (E102, sim-04c). Путь от
//! опроса службы до сцены на накопителе настоящий; подставная камера закрывается и открывается, как на телефоне.

use std::time::{Duration, Instant};

use camera_screen::RawSceneEndReason;
use raw_series::InterruptionCause;
use raw_series::scene::{SceneCompletion, SceneEnding, SceneReader, SceneStream, SegmentOpening, verify_scene};
use raw_series_recorder::StopReason;

use super::common::{MAIN_CAMERA, SECONDARY_CAMERA, events_named};
use super::scene_fakes::wait_until;
use super::scene_parts::{Harness, JournalMode};

/// Сколько камера закрыта на перевороте: заметно дольше срока тишины стенда, короче срока ожидания потока.
const FLIP_PAUSE: Duration = Duration::from_millis(200);

fn harness_with_resume_timeout(label: &str, stream_resume_timeout_ms: u32) -> Harness {
    Harness::with(label, JournalMode::EnabledByRawSceneToggle, |config| {
        config.recorder.frame_stall_timeout_ms = 100;
        config.recorder.stream_resume_timeout_ms = stream_resume_timeout_ms;
    })
}

fn frames_written(harness: &Harness) -> u64 {
    harness.camera.stream.counters().lossless_frames_queued
}

/// Служба опрашивает сцену, пока камера стенда отдаёт ещё хотя бы `frames` кадров.
fn poll_for_more_frames(harness: &mut Harness, frames: u64) {
    let goal = frames_written(harness) + frames;
    wait_until("сцена получила ещё кадры", || {
        assert!(harness.service.poll().is_none(), "сцена не кончается сама");
        harness.parts.camera.stream.counters().lossless_frames_queued >= goal
    });
}

#[test]
fn a_flip_there_and_back_keeps_the_scene_active_and_the_scene_on_disk_names_both_cameras() {
    let mut harness = harness_with_resume_timeout("service-flip", 10_000);
    harness.start_ok();
    harness.record_until_useful();

    for camera in [SECONDARY_CAMERA, MAIN_CAMERA] {
        harness.close_camera();
        let closed_at = Instant::now();
        wait_until("прошла пауза переворота", || {
            assert!(
                harness.service.poll().is_none(),
                "сцена кончилась, пока камера открывалась"
            );
            closed_at.elapsed() >= FLIP_PAUSE
        });
        assert!(harness.service.is_active());
        harness.open_camera(camera);
        poll_for_more_frames(&mut harness, 10);
    }
    let end = harness.stop_by_user();

    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    let directory = harness.scene_directories().remove(0);
    assert!(verify_scene(&directory).expect("проверяется").is_usable());
    let reader = SceneReader::open(&directory).expect("сцена читается");
    let openings: Vec<_> = reader
        .segments(SceneStream::Main)
        .expect("сегменты")
        .into_iter()
        .map(|segment| segment.opening.clone())
        .collect();
    assert_eq!(openings.len(), 3, "{openings:?}");
    for opening in &openings[1..] {
        assert!(
            matches!(
                opening,
                SegmentOpening::StreamChanged {
                    cause: InterruptionCause::CameraSwitched,
                    ..
                }
            ),
            "{opening:?}"
        );
    }
    let journal = std::fs::read_to_string(directory.join(format!(
        "{}.journal.jsonl",
        directory.file_name().expect("имя сцены").to_string_lossy()
    )))
    .expect("журнал сцены на месте");
    let lines: Vec<serde_json::Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала"))
        .collect();
    let cameras: Vec<_> = events_named(&lines, "scene_stream_changed")
        .into_iter()
        .map(|event| event["camera"].as_str().expect("камера названа").to_owned())
        .collect();
    assert_eq!(cameras, [SECONDARY_CAMERA, MAIN_CAMERA]);
}

#[test]
fn a_camera_that_never_returns_ends_the_scene_once_and_frees_the_stream_for_the_next_one() {
    let mut harness = harness_with_resume_timeout("service-gone", 300);
    harness.start_ok();
    harness.record_until_useful();

    harness.close_camera();
    let mut ended = None;
    wait_until("сцена кончилась сама", || {
        ended = harness.service.poll();
        ended.is_some()
    });
    let end = ended.expect("конец сцены");

    assert_eq!(end.reason, RawSceneEndReason::CameraInterrupted);
    assert!(!harness.service.is_active());
    assert!(harness.service.poll().is_none(), "второго конца нет");
    let directory = harness.scene_directories().remove(0);
    assert!(
        verify_scene(&directory).expect("проверяется").is_usable(),
        "записанное до отключения цело"
    );
    assert_eq!(
        SceneReader::open(&directory).expect("читается").completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::CameraInterrupted {
                cause: InterruptionCause::CameraDisconnected
            }
        }
    );
    assert!(harness.streams.has_consumer(), "очередь следующей сцены подключена");

    // Камера вернулась: следующая сцена снимается как обычно.
    harness.open_camera(MAIN_CAMERA);
    harness.start_ok();
    harness.record_until_useful();
    assert_eq!(harness.stop_by_user().reason, RawSceneEndReason::Stopped);
}

#[test]
fn going_to_background_in_the_middle_of_a_flip_is_the_reason_of_the_end() {
    let mut harness = harness_with_resume_timeout("service-flip-background", 30_000);
    harness.start_ok();
    harness.record_until_useful();

    harness.close_camera();
    let stopping = Instant::now();
    let end = harness.service.stop(StopReason::AppBackgrounded).expect("сцена шла");

    assert_eq!(end.reason, RawSceneEndReason::AppPaused);
    assert!(
        stopping.elapsed() < Duration::from_secs(10),
        "закрытие сцены переждало ожидание камеры"
    );
    let directory = harness.scene_directories().remove(0);
    assert!(verify_scene(&directory).expect("проверяется").is_usable());
}
