//! Смена камеры посреди сцены так, как её делает телефон: поток КОНЧАЕТСЯ (`end_stream`), и лишь потом начинается
//! новый (E102). Переворот, холодная смена объектива и пересборка сессии выглядят одинаково; сцена их переживает, а
//! отключение — конец, после которого новый поток не начался, — по-прежнему кончает её.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use raw_series::scene::{SceneEnding, SceneReader, SceneStream, SegmentFacts, SegmentOpening};
use raw_series::{FrameIndex, InterruptionCause};
use raw_series_recorder::{GateStatus, SceneRecorderConfig, StopReason};

/// Пауза «камера закрывается и открывается»: длиннее срока тишины из [`switch_rig`], короче срока ожидания потока.
const SWITCH_PAUSE: Duration = Duration::from_millis(250);

/// Стенд, у которого срок тишины КОРОЧЕ паузы переворота: если бы ожидание нового потока не владело своим сроком, сцену
/// оборвала бы «тишина».
fn switch_rig(label: &str, stream_resume_timeout_ms: u32) -> SceneRig {
    SceneRig::with_options(
        label,
        RigOptions {
            config: SceneRecorderConfig {
                frame_stall_timeout_ms: 100,
                stream_resume_timeout_ms,
                ..test_config()
            },
            ..RigOptions::default()
        },
    )
}

/// Переворот как на телефоне: поток кончился, пауза, начался поток другой камеры.
fn switch_camera(rig: &SceneRig, camera: &str) {
    rig.main.end_stream();
    std::thread::sleep(SWITCH_PAUSE);
    rig.main.restart_stream(camera);
}

#[test]
fn a_flip_to_the_other_camera_and_back_keeps_the_scene_and_names_both_switches() {
    let rig = switch_rig("flip", 10_000);
    let run = rig.prepare_ok("scene-flip");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 4);

    switch_camera(&rig, SECONDARY_CAMERA);
    rig.main.offer_settled(3);
    switch_camera(&rig, MAIN_CAMERA);
    rig.main.offer_settled(5);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped, "переворот — не конец сцены");
    finished.assert_verifies();
    let mut reader = finished.reader();
    let openings: Vec<_> = reader
        .segments(SceneStream::Main)
        .unwrap()
        .iter()
        .map(|segment| (segment.opening.clone(), segment.frames))
        .collect();
    let switched = SegmentOpening::StreamChanged {
        cause: InterruptionCause::CameraSwitched,
        frames_not_recorded_before: None,
    };
    assert_eq!(
        openings,
        [(SegmentOpening::StreamOpened, 4), (switched.clone(), 3), (switched, 5),],
        "каждая камера — свой сегмент с причиной «камеру сменили»"
    );
    let cameras: Vec<String> = [3, 4, 7]
        .map(|index| {
            let frame = reader.frame(SceneStream::Main, FrameIndex(index)).unwrap();
            frame.passport.stream.camera.as_str().to_owned()
        })
        .to_vec();
    assert_eq!(cameras, [MAIN_CAMERA, SECONDARY_CAMERA, MAIN_CAMERA]);
    // Ни один кадр не пропал и не перепутан: номера подряд, байты те, что отдала камера.
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(sequences, (boundary.0..boundary.0 + 12).collect::<Vec<_>>());
    for (index, sequence) in sequences.iter().enumerate() {
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index as u64),
            rig.main.bytes_of(*sequence)
        );
    }
    assert_eq!(
        reader.camera_description(SECONDARY_CAMERA).unwrap(),
        Some(description_bytes_of(SECONDARY_CAMERA)),
        "новая камера описана в сцене"
    );
    // Журнал называет обе смены, хотя ни один кадр не выброшен: без записи пауза в кадрах осталась бы без причины.
    let changes = events_named(&finished.journal_lines, "scene_stream_changed");
    assert_eq!(changes.len(), 2, "{changes:?}");
    let first_switch = boundary.0 + 4;
    assert_eq!(changes[0]["stream"], "main");
    assert_eq!(changes[0]["cause"], "camera_switched");
    assert_eq!(changes[0]["camera"], SECONDARY_CAMERA);
    assert_eq!(changes[0]["last_seq"], first_switch - 1);
    assert_eq!(changes[0]["seq"], first_switch);
    assert_eq!(
        changes[0]["last_sensor_ns"],
        rig.main.timestamp_of(first_switch - 1).as_nanos()
    );
    assert_eq!(changes[0]["sensor_ns"], rig.main.timestamp_of(first_switch).as_nanos());
    assert_eq!(changes[0]["discarded"], 0);
    assert_eq!(changes[1]["camera"], MAIN_CAMERA);
    assert_eq!(changes[1]["seq"], first_switch + 3);
}

#[test]
fn a_rebuilt_session_of_the_same_camera_is_a_restart_not_a_camera_switch() {
    let rig = switch_rig("rebuild", 10_000);
    let run = rig.prepare_ok("scene-rebuild");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    switch_camera(&rig, MAIN_CAMERA);
    rig.main.offer_settled(3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let segments = segments_of(&finished.reader());
    assert_eq!(segments.len(), 2);
    assert_eq!(
        segments[1].opening,
        SegmentOpening::StreamChanged {
            cause: InterruptionCause::StreamRestarted,
            frames_not_recorded_before: None,
        }
    );
    let changes = events_named(&finished.journal_lines, "scene_stream_changed");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["cause"], "stream_restarted");
}

#[test]
fn frames_waiting_in_the_queue_at_the_flip_are_a_named_gap() {
    let rig = switch_rig("flip-queue", 10_000);
    let run = rig.prepare_ok("scene-flip-queue");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    rig.main.read_gate.close();
    rig.main.offer_next_frame();
    wait_for("чтение встало у ворот", || {
        rig.main.read_gate.blocked_reads() == 1
    });
    let first_dropped = rig.main.offer_next_frame();
    let last_dropped = rig.main.offer_next_frame();

    rig.main.end_stream();
    rig.main.read_gate.open_for_good();
    rig.main.restart_stream(SECONDARY_CAMERA);
    rig.main.offer_settled(3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let segments = segments_of(&reader);
    let SegmentOpening::StreamChanged {
        cause: InterruptionCause::CameraSwitched,
        frames_not_recorded_before: Some(dropped),
    } = &segments[1].opening
    else {
        panic!("сегмент обязан назвать выброшенные кадры: {:?}", segments[1].opening);
    };
    assert_eq!(dropped.count.get(), 2);
    assert_eq!(
        (dropped.first_sequence.0, dropped.last_sequence.0),
        (first_dropped, last_dropped)
    );
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert!(!sequences.contains(&first_dropped) && !sequences.contains(&last_dropped));
    let events = events_named(&finished.journal_lines, "scene_frames_discarded");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["first_seq"], first_dropped);
    assert_eq!(events[0]["last_seq"], last_dropped);
    let changes = events_named(&finished.journal_lines, "scene_stream_changed");
    assert_eq!(changes[0]["discarded"], 2);
    assert_eq!(changes[0]["last_seq"], first_dropped - 1);
    assert_eq!(changes[0]["seq"], last_dropped + 1);
}

/// Накопитель не успел, очередь переполнилась, и тут же камеру сменили (телефон, 19.12.2026). Сцена кончается потерей, но
/// кадры перед потерянным, которые смена выбросила из очереди, обязаны быть названы: молчаливых дыр нет.
#[test]
fn frames_before_a_lost_one_that_the_switch_discarded_are_named_before_the_scene_ends() {
    let rig = switch_rig("loss-then-flip", 10_000);
    let run = rig.prepare_ok("scene-loss-flip");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    rig.main.read_gate.close();
    let last_recorded = rig.main.offer_next_frame();
    wait_for("чтение встало у ворот", || {
        rig.main.read_gate.blocked_reads() == 1
    });
    let queued = rig.config.queue_depth.get() as u64;
    for _ in 0..queued {
        rig.main.offer_next_frame();
    }
    let lost = rig.main.offer_next_frame();

    rig.main.end_stream();
    rig.main.read_gate.open_for_good();
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert!(
        matches!(ending, SceneEnding::RecorderLost { sequence: Some(named), .. } if named.0 == lost),
        "{ending:?}"
    );
    finished.assert_verifies();
    let sequences = recorded_sequences(&mut finished.reader(), SceneStream::Main);
    assert_eq!(sequences, (boundary.0..=last_recorded).collect::<Vec<_>>());
    let discarded = events_named(&finished.journal_lines, "scene_frames_discarded");
    assert_eq!(discarded.len(), 1, "{discarded:?}");
    assert_eq!(discarded[0]["first_seq"], last_recorded + 1);
    assert_eq!(discarded[0]["last_seq"], lost - 1, "всё до потерянного кадра названо");
    assert_eq!(discarded[0]["count"], queued);
}

#[test]
fn a_stream_that_never_comes_back_is_a_disconnect_but_only_after_the_whole_wait() {
    let resume_timeout = Duration::from_millis(400);
    let rig = switch_rig("disconnect", 400);
    let run = rig.prepare_ok("scene-disconnect");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    // В очереди остаётся кадр: камера ушла насовсем, и это не дыра в сцене, а кадр после её конца.
    rig.main.read_gate.close();
    rig.main.offer_next_frame();
    wait_for("чтение встало у ворот", || {
        rig.main.read_gate.blocked_reads() == 1
    });
    rig.main.offer_next_frame();

    let ended_at = Instant::now();
    rig.main.end_stream();
    rig.main.read_gate.open_for_good();
    let ending = rig.wait_for_self_ending(&run);
    let waited = ended_at.elapsed();
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        ending,
        SceneEnding::CameraInterrupted {
            cause: InterruptionCause::CameraDisconnected
        }
    );
    assert!(waited >= resume_timeout, "сцена сдалась раньше срока: {waited:?}");
    finished.assert_verifies();
    assert_eq!(
        recorded_sequences(&mut finished.reader(), SceneStream::Main),
        (boundary.0..boundary.0 + 3).collect::<Vec<_>>(),
        "записанное до отключения цело"
    );
    assert!(
        events_named(&finished.journal_lines, "scene_frames_discarded").is_empty(),
        "сцена на смене не продолжилась: называть пропуск посреди неё нечестно"
    );
    let ended = events_named(&finished.journal_lines, "scene_ended");
    assert_eq!(ended[0]["reason"], "camera_interrupted");
    assert_eq!(ended[0]["last_seq"], boundary.0 + 2);
}

#[test]
fn a_new_stream_that_gives_no_frames_is_a_disconnect_too() {
    let resume_timeout = Duration::from_millis(400);
    let rig = switch_rig("silent-stream", 400);
    let run = rig.prepare_ok("scene-silent");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    let ended_at = Instant::now();
    rig.main.end_stream();
    // Сессия собралась и развалилась (откат частоты, отказ HAL), потом собралась снова, но кадров не дала.
    rig.main.restart_stream(SECONDARY_CAMERA);
    rig.main.end_stream();
    rig.main.restart_stream(SECONDARY_CAMERA);
    let ending = rig.wait_for_self_ending(&run);
    let waited = ended_at.elapsed();
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        ending,
        SceneEnding::CameraInterrupted {
            cause: InterruptionCause::CameraDisconnected
        }
    );
    assert!(waited >= resume_timeout, "сцена сдалась раньше срока: {waited:?}");
    finished.assert_verifies();
    assert_eq!(
        segments_of(&finished.reader()).len(),
        1,
        "поток без кадров сегмента не открывает"
    );
}

#[test]
fn several_switches_before_the_first_new_frame_are_one_switch_of_the_scene() {
    let rig = switch_rig("flip-flip", 10_000);
    let run = rig.prepare_ok("scene-flip-flip");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    // Человек нажал переворот три раза подряд: две первые камеры не успели дать ни кадра.
    rig.main.end_stream();
    rig.main.restart_stream(SECONDARY_CAMERA);
    rig.main.end_stream();
    rig.main.restart_stream(MAIN_CAMERA);
    rig.main.end_stream();
    std::thread::sleep(SWITCH_PAUSE);
    rig.main.restart_stream(SECONDARY_CAMERA);
    rig.main.offer_settled(4);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let segments = segments_of(&reader);
    assert_eq!(segments.len(), 2, "сегмент открывает кадр, а не попытка");
    assert_eq!(
        segments[1].opening,
        SegmentOpening::StreamChanged {
            cause: InterruptionCause::CameraSwitched,
            frames_not_recorded_before: None,
        }
    );
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (boundary.0..boundary.0 + 7).collect::<Vec<_>>()
    );
}

#[test]
fn stopping_while_the_new_camera_is_not_there_yet_does_not_wait_for_it() {
    // Срок ожидания заведомо больше любого разумного стопа: если стоп его пережидает, тест это увидит.
    let resume_timeout = Duration::from_secs(30);
    for (reason, expected) in [
        (StopReason::ByUser, SceneEnding::Stopped),
        (StopReason::AppBackgrounded, SceneEnding::AppBackgrounded),
    ] {
        let rig = switch_rig("stop-in-flip", 30_000);
        let run = rig.prepare_ok("scene-stop-in-flip");
        let boundary = rig.start_recording(&run, 1);
        rig.main.offer_settled(1 + 3);
        rig.main.end_stream();
        // Рекордер уже узнал о конце потока и ждёт новый.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(run.scene.snapshot().ending, None, "конец потока сцену не кончает");

        let stop_requested = Instant::now();
        let finished = rig.stop_and_finish(run, reason);
        let stopping = stop_requested.elapsed();
        rig.assert_no_leaked_leases();

        assert!(
            stopping < resume_timeout / 3,
            "стоп переждал ожидание камеры: {stopping:?}"
        );
        assert_eq!(finished.ending, expected, "причина — стоп, а не отключение камеры");
        finished.assert_verifies();
        assert_eq!(
            recorded_sequences(&mut finished.reader(), SceneStream::Main),
            (boundary.0..boundary.0 + 3).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_flip_between_the_chosen_boundary_and_its_first_frame_starts_the_scene_on_the_new_camera() {
    let rig = switch_rig("flip-before-start", 10_000);
    let run = rig.prepare_ok("scene-flip-before-start");
    // Граница впереди на три кадра, а камеру переворачивают раньше, чем она наступит.
    let boundary = boundary_ahead(&rig, 3);
    run.scene.propose_gate(boundary).expect("граница впереди");
    rig.main.offer_settled(1);
    switch_camera(&rig, SECONDARY_CAMERA);
    run.scene.confirm_gate(boundary).expect("граница подтверждена");
    rig.main.offer_settled(2 + 4);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (boundary.0..boundary.0 + 4).collect::<Vec<_>>()
    );
    let first = reader.frame(SceneStream::Main, FrameIndex(0)).unwrap();
    assert_eq!(first.passport.stream.camera.as_str(), SECONDARY_CAMERA);
    assert!(
        events_named(&finished.journal_lines, "scene_frames_discarded").is_empty()
            && events_named(&finished.journal_lines, "scene_stream_changed").is_empty(),
        "до первого кадра сцены менять и пропускать было нечего: сцена просто начинается на новой камере"
    );
}

#[test]
fn a_flip_that_drops_the_first_frames_of_the_scene_refuses_that_start_and_a_new_boundary_works() {
    let rig = switch_rig("flip-on-start", 10_000);
    let run = rig.prepare_ok("scene-flip-on-start");
    let refused = boundary_ahead(&rig, 1);
    run.scene.propose_gate(refused).expect("граница впереди");
    rig.main.offer_settled(1 + 2);
    // Придержанные кадры старой камеры и кадр новой в одну сцену до её начала не складываются.
    switch_camera(&rig, SECONDARY_CAMERA);
    rig.main.offer_next_frame();
    wait_for("старт по этой границе отказан", || {
        run.scene.snapshot().gate == GateStatus::HoldOverflowed { from: refused }
    });
    run.scene.cancel_gate(refused).expect("граница отменена");

    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    assert_eq!(
        recorded_sequences(&mut finished.reader(), SceneStream::Main),
        (boundary.0..boundary.0 + 3).collect::<Vec<_>>()
    );
}

/// Dual-Cam: переворот на фронтальную закрывает вторую камеру. Сцена идёт дальше с одной основной, а вернувшаяся
/// вторая снова пишется (решение владельца 19.12.2026).
#[test]
fn a_second_camera_that_leaves_does_not_end_the_scene_and_is_recorded_again_when_it_returns() {
    let rig = SceneRig::with_options(
        "dual-flip",
        RigOptions {
            config: SceneRecorderConfig {
                frame_stall_timeout_ms: 100,
                stream_resume_timeout_ms: 200,
                ..test_config()
            },
            with_secondary_camera: true,
            ..RigOptions::default()
        },
    );
    let secondary = rig.secondary.as_ref().expect("вторая камера");
    let run = rig.prepare_ok("scene-dual-flip");
    rig.start_recording(&run, 2);
    let both = |frames: u64| {
        for _ in 0..frames {
            rig.main.offer_next_frame();
            secondary.offer_next_frame();
            rig.main.settle();
            secondary.settle();
        }
    };
    both(2 + 4);
    let secondary_before = run.scene.snapshot().secondary.expect("второй поток").frames_written;
    assert!(secondary_before > 0, "вторая камера уже пишется");

    secondary.end_stream();
    // Основная камера снимает дольше срока ожидания второй: её кадры не дают сцене ни замереть, ни кончиться.
    let gone_since = Instant::now();
    let mut main_alone = 0;
    while gone_since.elapsed() < Duration::from_millis(450) {
        rig.main.offer_settled(1);
        main_alone += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(run.scene.snapshot().ending, None, "уход второй камеры — не конец сцены");

    secondary.restart_stream(SECONDARY_CAMERA);
    both(5);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let reader = finished.reader();
    assert!(
        segments_of(&reader).iter().map(|segment| segment.frames).sum::<u64>() >= main_alone,
        "основная камера писалась всё это время"
    );
    let secondary_segments: Vec<_> = reader
        .segments(SceneStream::Secondary)
        .unwrap()
        .into_iter()
        .map(|segment| (segment.opening.clone(), segment.frames))
        .collect();
    assert_eq!(secondary_segments.len(), 2, "{secondary_segments:?}");
    assert_eq!(
        secondary_segments[1],
        (
            SegmentOpening::StreamChanged {
                cause: InterruptionCause::StreamRestarted,
                frames_not_recorded_before: None,
            },
            5
        )
    );
    let gone = events_named(&finished.journal_lines, "scene_stream_ended");
    assert_eq!(gone.len(), 1, "уход назван один раз: {gone:?}");
    assert_eq!(gone[0]["stream"], "secondary");
    let returned = events_named(&finished.journal_lines, "scene_stream_changed");
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0]["stream"], "secondary");
    assert_eq!(returned[0]["last_seq"], gone[0]["last_seq"]);
}

/// Сегменты основного потока сцены.
fn segments_of(reader: &SceneReader) -> Vec<SegmentFacts> {
    reader
        .segments(SceneStream::Main)
        .expect("сегменты читаются")
        .into_iter()
        .cloned()
        .collect()
}

/// Граница на `lead_frames` кадров впереди того, что камера отдаст следующим.
fn boundary_ahead(rig: &SceneRig, lead_frames: u64) -> camera_contract::frame_passport::FrameSequence {
    camera_contract::frame_passport::FrameSequence(rig.next_main_sequence() + lead_frames)
}

/// Новая память посреди сцены — это десятки миллисекунд на каждый кадр (замер на телефоне 19.12.2026), и смена камеры без
/// паузы кончала сцену потерей рекордера. Поэтому ячейки переживают смену: и на кадр меньше, и на кадр чуть больше.
#[test]
fn a_switch_to_a_slightly_larger_frame_and_back_keeps_the_memory_of_the_cells() {
    let cells_reallocated = record_a_visit_to(SLIGHTLY_LARGER_CAMERA, "larger");
    assert_eq!(cells_reallocated, 0, "кадр поместился в запас ячеек");
}

/// Кадр, который в запас не помещается, сцену не портит: память берётся заново, и счётчик об этом говорит.
#[test]
fn a_switch_to_a_frame_that_does_not_fit_takes_new_memory_and_counts_it() {
    let cells_reallocated = record_a_visit_to(TWICE_LARGER_CAMERA, "twice");
    let cells = test_config().staging_cells.get() as u64;
    assert_eq!(
        cells_reallocated, cells,
        "каждая ячейка выделена заново один раз, обратно — уже нет"
    );
}

/// Сцена «своя камера → `visited` → своя камера»: у каждой столько кадров, что в деле побывают все ячейки. Проверяет
/// байты каждого кадра и возвращает, сколько ячеек выделено заново.
fn record_a_visit_to(visited: &str, label: &str) -> u64 {
    let rig = switch_rig(label, 10_000);
    let frames_each = 2 * rig.config.staging_cells.get() as u64;
    let run = rig.prepare_ok("scene-cells");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + frames_each);
    switch_camera(&rig, visited);
    rig.main.offer_settled(frames_each);
    switch_camera(&rig, MAIN_CAMERA);
    rig.main.offer_settled(frames_each);
    let cells_reallocated = run.scene.snapshot().counters.staging_cells_reallocated;
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (boundary.0..boundary.0 + 3 * frames_each).collect::<Vec<_>>()
    );
    for (index, sequence) in (0u64..).zip(&sequences) {
        let camera = if (frames_each..2 * frames_each).contains(&index) {
            visited
        } else {
            MAIN_CAMERA
        };
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index),
            rig.main.bytes_from(*sequence, camera),
            "кадр {index} камеры {camera}"
        );
    }
    cells_reallocated
}
