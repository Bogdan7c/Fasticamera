//! Тесты разности счётчиков потерь: что считается потерей кадра, что нет, и что накопленное ДО записи не попадает.

use super::*;

/// Счётчики рендера, где у каждого поля своё простое число (разность видна по каждому полю).
fn integrity(scale: u64) -> RenderRecordingIntegrity {
    RenderRecordingIntegrity {
        frames_composed: 1_000 * scale,
        camera_lost_frames: 2 * scale,
        encoder_busy_frames: 3 * scale,
        encoder_busy_duplicate_frames: 5 * scale,
        encoder_error_frames: 7 * scale,
        render_not_live_frames: 11 * scale,
        stop_tail_timeouts: 13 * scale,
        steps_waited_for_encoder_image: 17 * scale,
        source_unavailable_frames: 19 * scale,
        before_start_frames: 23 * scale,
        lookahead_frames_discarded: 29 * scale,
        video_clock_failures: 31 * scale,
        step_submit_failures: 37 * scale,
        step_rings_leaked: 41 * scale,
        front_duplicate_collided: 43 * scale,
        front_duplicate_unwritten: 47 * scale,
        hidden_frame_fillers: 53 * scale,
        hidden_frames_unfilled: 59 * scale,
        encoders_lost: 61 * scale,
        ..RenderRecordingIntegrity::default()
    }
}

#[test]
fn only_the_growth_between_press_and_saved_file_is_counted() {
    let before = integrity(3);
    let after = integrity(5);

    let losses = RecordingLosses::between(&before, &after);

    // Каждое поле — разность (5 − 3) × его число: накопленное до записи (3 ×) в итог не попало.
    assert_eq!(losses.frames_composed, 2_000);
    assert_eq!(losses.camera_lost_frames, 4);
    assert_eq!(losses.encoder_busy_frames, 6);
    assert_eq!(losses.encoder_busy_duplicate_frames, 10);
    assert_eq!(losses.encoder_error_frames, 14);
    assert_eq!(losses.render_not_live_frames, 22);
    assert_eq!(losses.stop_tail_timeouts, 26);
    assert_eq!(losses.steps_waited_for_encoder_image, 34);
    assert_eq!(losses.source_unavailable_frames, 38);
    assert_eq!(losses.before_start_frames, 46);
    assert_eq!(losses.lookahead_frames_discarded, 58);
    assert_eq!(losses.video_clock_failures, 62);
    assert_eq!(losses.step_submit_failures, 74);
    assert_eq!(losses.step_rings_leaked, 82);
    assert_eq!(losses.front_duplicate_collided, 86);
    assert_eq!(losses.front_duplicate_unwritten, 94);
    assert_eq!(losses.hidden_frame_fillers, 106);
    assert_eq!(losses.hidden_frames_unfilled, 118);
    assert_eq!(losses.encoders_lost, 122);
}

#[test]
fn a_recording_without_any_new_loss_reports_zero_even_after_a_lossy_past() {
    let lossy_past = integrity(4);

    let losses = RecordingLosses::between(&lossy_past, &lossy_past);

    assert_eq!(losses, RecordingLosses::default());
    assert_eq!(losses.frames_lost(), 0);
    assert_eq!(losses.faults(), 0);
    assert_eq!(
        serde_json::to_value(&losses).expect("json"),
        serde_json::json!({}),
        "нулевые поля в отчёт не пишутся"
    );
}

#[test]
fn frames_lost_sums_exactly_the_frame_loss_causes_and_not_the_facts_of_a_recording() {
    let losses = RecordingLosses::between(&RenderRecordingIntegrity::default(), &integrity(1));

    // camera_lost 2 + busy 3 + busy_duplicate 5 + error 7 + not_live 11 + source 19 + unfilled 59 + unwritten 47
    // + submit 37. Дубль, отданный живому кадру (collided 43), потерей не считается: он в группе повторов.
    assert_eq!(losses.frames_lost(), 2 + 3 + 5 + 7 + 11 + 19 + 59 + 47 + 37);
    assert_eq!(RepeatedFrames::of(&losses).front_duplicates_given_to_live_frames, 43);
    // Сбои без числа кадров: хвост стопа 13 + часы 31 + утёкшие кольца 41.
    assert_eq!(losses.faults(), 13 + 31 + 41);
    // Факты записи (записано, до границы старта, ждали картинку, заполнители, look-ahead) в потери не входят.
    let facts_only = RecordingLosses {
        frames_composed: 999,
        before_start_frames: 9,
        steps_waited_for_encoder_image: 99,
        hidden_frame_fillers: 5,
        lookahead_frames_discarded: 3,
        ..RecordingLosses::default()
    };
    assert_eq!(facts_only.frames_lost(), 0);
    assert_eq!(facts_only.faults(), 0);
}

#[test]
fn a_counter_that_went_backwards_does_not_panic_or_wrap() {
    let losses = RecordingLosses::between(&integrity(5), &integrity(1));

    assert_eq!(losses, RecordingLosses::default());
}

#[test]
fn the_slot_hands_the_measurement_over_once() {
    let slot = MeasurementSlot::default();
    assert!(slot.take().is_none(), "пустой слот ничего не отдаёт");
    let measurement = RecordingMeasurement {
        integrity_before: integrity(1),
        integrity_after: integrity(2),
        stabilizer: StabilizerWindow::default(),
        denoiser: DenoiserWindow::default(),
        three_a: ThreeAWindow::default(),
        timing_at_stop: VideoPathTiming::default(),
        gpu_work_suppression_at_stop: GpuWorkSuppression::NONE,
        suppression_confirmed: true,
        late_latch: LateLatchMode::Disabled,
        recorded_ms: 60_000,
        window_ms: 59_900,
        session_fps: Some(59.9),
        stream_fps: Some(60),
        actions: Vec::new(),
        warnings: Vec::new(),
    };
    let shared = slot.clone();
    shared.store(measurement.clone());

    assert_eq!(
        slot.take(),
        Some(measurement),
        "шаг пишет в клон, сценарий читает из своего: слот общий"
    );
    assert!(slot.take().is_none(), "второй раз слот пуст");
}
