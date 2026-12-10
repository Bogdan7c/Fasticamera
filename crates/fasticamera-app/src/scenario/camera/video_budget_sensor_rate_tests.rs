//! Тесты частоты сенсора за запись: чистые 60, запись с паузой, настоящий поток 30 к/с, запись с потерями, повторы.

use super::*;
use crate::scenario::camera::video_render_integrity::RecordingStartView;

const FIRST_FRAME_NS: i64 = 7_000_000_000;

/// Счётчики на стопе: `frames` кадров в файле, метка первого кадра `FIRST_FRAME_NS`, последний кадр отдан кодеру через
/// `span_ns` после первого.
fn after_recording(frames: u64, span_ns: i64) -> RenderRecordingIntegrity {
    RenderRecordingIntegrity {
        recording_start: Some(RecordingStartView {
            requested_ns: FIRST_FRAME_NS,
            effective_ns: FIRST_FRAME_NS,
            gap_frames: 0,
            first_frame_sensor_ts_ns: Some(FIRST_FRAME_NS),
            start_shift_ns: 0,
        }),
        frames_composed: frames,
        last_submitted_pts_ns: Some(FIRST_FRAME_NS + span_ns),
        ..RenderRecordingIntegrity::default()
    }
}

/// Метки кадров потока `fps` к/с: `frames` кадров покрывают `frames - 1` периодов.
fn span_of(frames: u64, fps: i64) -> i64 {
    i64::try_from(frames - 1).expect("кадры") * 1_000_000_000 / fps
}

fn fps_of(before: &RenderRecordingIntegrity, after: &RenderRecordingIntegrity) -> f64 {
    recording_sensor_fps(before, after).expect("частота считается")
}

#[test]
fn a_clean_sixty_fps_recording_gives_sixty() {
    let before = RenderRecordingIntegrity::default();
    let after = after_recording(600, span_of(600, 60));
    let fps = fps_of(&before, &after);
    assert!((fps - 60.0).abs() < 0.01, "{fps}");
}

#[test]
fn a_recording_with_a_pause_still_gives_sixty_because_file_stamps_already_exclude_the_pause() {
    let before = RenderRecordingIntegrity::default();
    // 10 с записи по 60 к/с (600 кадров) и пауза 2 с посреди неё. Метки файла после паузы сдвинуты на её длину
    // (`pts = sensor_ts - paused_offset`), поэтому последний `pts` отстоит от первого кадра на 10 с, а не на 12.
    let after = after_recording(600, span_of(600, 60));
    let fps = fps_of(&before, &after);
    assert!((fps - 60.0).abs() < 0.01, "пауза не должна снижать частоту: {fps}");
}

#[test]
fn the_rate_from_real_render_diagnostics_of_a_paused_recording_is_the_frame_rate() {
    use render_loop::viewfinder::{RecordingStartReport, VideoProbeSinkDiagnostics, VideoProbeSubmittedStamp};
    // Форма данных рендера из его собственного теста паузы (`vulkan_video_probe`): метки отправленных кадров идут без
    // разрыва (0, 1 до паузы и 5, 6 после неё со сдвигом), `paused_offset_ns` при этом ненулевой, кадры паузы не в файле.
    let step_ns = 1_000_000_000 / 60;
    let diagnostics = VideoProbeSinkDiagnostics {
        recording_start: Some(RecordingStartReport {
            requested_ns: FIRST_FRAME_NS,
            effective_ns: FIRST_FRAME_NS,
            gap_frames: 0,
            first_frame_sensor_ts_ns: Some(FIRST_FRAME_NS),
        }),
        frames_composed: 4,
        paused_offset_ns: 3 * step_ns,
        submitted_stamps: (0..4)
            .map(|index| VideoProbeSubmittedStamp {
                seq: index as u64 + 1,
                present_id: index as u32,
                sensor_timestamp_ns: FIRST_FRAME_NS + step_ns * index,
            })
            .collect(),
        ..VideoProbeSinkDiagnostics::default()
    };
    let after = RenderRecordingIntegrity::of(&diagnostics);
    let fps = fps_of(&RenderRecordingIntegrity::default(), &after);
    assert!(
        (fps - 60.0).abs() < 0.01,
        "частота записи с паузой по данным рендера: {fps}"
    );
}

#[test]
fn a_genuine_thirty_fps_stream_gives_thirty_and_is_not_masked() {
    let before = RenderRecordingIntegrity::default();
    let after = after_recording(300, span_of(300, 30));
    let fps = fps_of(&before, &after);
    assert!((fps - 30.0).abs() < 0.01, "настоящие 30 к/с остаются 30: {fps}");
}

#[test]
fn losses_do_not_lower_the_sensor_rate_and_stay_visible_in_the_counters() {
    let before = RenderRecordingIntegrity::default();
    // Сенсор отдал 600 кадров по 60 к/с; в файл дошло 540, потеряно 60 разных причин.
    let mut after = after_recording(540, span_of(600, 60));
    after.camera_lost_frames = 20;
    after.queue_overflow_frames = 15;
    after.encoder_busy_frames = 25;
    let fps = fps_of(&before, &after);
    assert!((fps - 60.0).abs() < 0.01, "потери не снижают частоту сенсора: {fps}");
    let losses = RecordingLosses::between(&before, &after);
    assert_eq!(losses.frames_lost(), 60, "потери видны в счётчиках");
    assert_eq!(losses.sensor_frames_of_recording(), 600);
}

#[test]
fn repeated_frames_are_not_sensor_frames_and_lost_duplicates_are_not_sensor_losses() {
    let before = RenderRecordingIntegrity::default();
    // Фронталка 30 к/с, файл 60 к/с: 300 кадров сенсора за 10 с записаны по два раза (600 в файле), один дубль потерян.
    let mut after = after_recording(600, span_of(300, 30));
    after.front_doubled_frames = 300;
    after.front_duplicate_unwritten = 1;
    let fps = fps_of(&before, &after);
    assert!(
        (fps - 30.0).abs() < 0.01,
        "повторы кадров не повышают частоту сенсора: {fps}"
    );
    let losses = RecordingLosses::between(&before, &after);
    assert_eq!(losses.frames_lost(), 1, "потерянный дубль остаётся потерей файла");
    assert_eq!(losses.sensor_frames_lost(), 0, "но кадром сенсора он не был");
}

#[test]
fn hidden_frame_fillers_count_as_the_sensor_frames_they_replace() {
    let before = RenderRecordingIntegrity::default();
    let mut after = after_recording(600, span_of(600, 60));
    after.hidden_frame_fillers = 40;
    let fps = fps_of(&before, &after);
    assert!(
        (fps - 60.0).abs() < 0.01,
        "заполнитель стоит на метке настоящего кадра: {fps}"
    );
}

#[test]
fn without_start_stamps_or_with_fewer_than_two_frames_there_is_no_rate() {
    let before = RenderRecordingIntegrity::default();
    assert_eq!(
        recording_sensor_fps(&before, &RenderRecordingIntegrity::default()),
        None
    );
    let mut one_frame = after_recording(1, 0);
    assert_eq!(recording_sensor_fps(&before, &one_frame), None);
    one_frame.last_submitted_pts_ns = None;
    assert_eq!(recording_sensor_fps(&before, &one_frame), None);
    // Метка последнего кадра не позже метки первого: окна нет, частоты нет (а не отрицательное число).
    assert_eq!(recording_sensor_fps(&before, &after_recording(10, 0)), None);
}
