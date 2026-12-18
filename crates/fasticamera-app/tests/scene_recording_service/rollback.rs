//! Отказ старта откатывает всё начатое: каталог, журнал, копию ответа, потребителя очереди, границу рендера.

use std::sync::atomic::Ordering;

use camera_android::FullResultCopyMode;
use camera_screen::RawSceneEndReason;
use fasticamera::scene_recording::StartRefusal;
use raw_series::scene::{SceneCompletion, SceneEnding, SceneReader, SceneStream, verify_scene};

use super::scene_fakes::RenderScript;
use super::scene_parts::{Harness, JournalMode};

/// После отказа платформа в исходном состоянии, а следующая сцена снимается нормально: откат был полным.
fn assert_clean_then_scene_works(harness: &mut Harness) {
    assert!(!harness.service.is_active());
    assert!(
        harness.scene_directories().is_empty(),
        "каталог несостоявшейся сцены стёрт: {:?}",
        harness.scene_directories()
    );
    assert!(harness.streams.has_consumer(), "потребитель очереди подключён заново");
    assert_ne!(
        harness.copy.history().last(),
        Some(&FullResultCopyMode::On),
        "копия полного ответа не осталась включённой: {:?}",
        harness.copy.history()
    );
    harness.render.script([RenderScript::Armed]);
    harness.start_ok();
    harness.record_until_useful();
    let end = harness.stop_by_user();
    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    let directories = harness.scene_directories();
    assert_eq!(directories.len(), 1);
    assert!(verify_scene(&directories[0]).expect("проверяется").is_usable());
}

#[test]
fn render_refusing_the_boundary_rolls_everything_back() {
    let mut harness = Harness::new("render-refused");
    harness.render.script([RenderScript::Refused("видеопуть не взведён")]);
    let refusal = harness.start().expect_err("рендер отказал");
    assert!(matches!(refusal, StartRefusal::BoundaryRefused { .. }), "{refusal}");
    assert_eq!(harness.streams.inputs_taken.load(Ordering::SeqCst), 1);
    assert_eq!(harness.streams.fresh_consumers_attached.load(Ordering::SeqCst), 1);
    let finished = harness.render.finished.lock().unwrap().clone();
    // Отказавший рендер ничего не взводил: «конец сцены» ему не шлют (он мог бы прервать чужую сцену).
    assert!(finished.is_empty(), "рендеру отмена не нужна: {finished:?}");
    assert_clean_then_scene_works(&mut harness);
    harness.stop_camera();
}

#[test]
fn render_silence_times_out_cancels_the_boundary_and_rolls_back() {
    let mut harness = Harness::new("render-silent");
    harness.render.script([RenderScript::NoAnswer]);
    let refusal = harness.start().expect_err("рендер молчит");
    assert!(matches!(refusal, StartRefusal::BoundaryNoAnswer { .. }), "{refusal}");
    assert_eq!(harness.render.finished.lock().unwrap().len(), 1);
    assert_clean_then_scene_works(&mut harness);
    harness.stop_camera();
}

#[test]
fn undeliverable_command_rolls_back_without_telling_a_render_that_never_heard() {
    let mut harness = Harness::new("render-gone");
    harness.render.script([RenderScript::Undeliverable]);
    let refusal = harness.start().expect_err("команда не доставлена");
    assert!(matches!(refusal, StartRefusal::RenderLink(_)), "{refusal}");
    assert_clean_then_scene_works(&mut harness);
    harness.stop_camera();
}

#[test]
fn boundary_already_past_is_retried_further_ahead_and_the_scene_starts() {
    let mut harness = Harness::new("already-past");
    let next = harness.camera.offered.load(Ordering::SeqCst);
    // Рендер уже принял кадры дальше нашей границы: следующая попытка обязана выбрать границу ЗА ними.
    let last_processed = next + 20;
    harness
        .render
        .script([RenderScript::AlreadyPast { last_processed }, RenderScript::Armed]);
    harness.start_ok();
    let boundaries = harness.render.boundaries.lock().unwrap().clone();
    assert_eq!(boundaries.len(), 2, "две попытки границы: {boundaries:?}");
    assert!(
        boundaries[0].0 != boundaries[1].0,
        "у каждой попытки свой номер запроса"
    );
    assert!(
        boundaries[1].1 > last_processed,
        "вторая граница {} не за {last_processed}",
        boundaries[1].1
    );
    harness.record_until_useful();
    let end = harness.stop_by_user();
    assert_eq!(end.reason, RawSceneEndReason::Stopped);
    let directories = harness.scene_directories();
    let mut reader = SceneReader::open(&directories[0]).expect("читается");
    let first = reader
        .frame(SceneStream::Main, raw_series::FrameIndex(0))
        .expect("кадр")
        .passport
        .sequence;
    assert!(
        first.0 >= boundaries[1].1,
        "кадры сцены начинаются с границы: {} против {}",
        first.0,
        boundaries[1].1
    );
    harness.stop_camera();
}

#[test]
fn boundary_attempts_exhausted_is_a_named_refusal() {
    let mut harness = Harness::new("attempts");
    let far = harness.camera.offered.load(Ordering::SeqCst) + 100_000;
    harness.render.script([
        RenderScript::AlreadyPast { last_processed: far },
        RenderScript::AlreadyPast { last_processed: far },
        RenderScript::AlreadyPast { last_processed: far },
    ]);
    let refusal = harness.start().expect_err("попытки кончились");
    assert!(
        matches!(refusal, StartRefusal::BoundaryAttemptsExhausted { attempts: 3 }),
        "{refusal}"
    );
    assert_clean_then_scene_works(&mut harness);
    harness.stop_camera();
}

#[test]
fn missing_white_refuses_before_touching_the_stream() {
    let mut harness = Harness::new("no-white");
    *harness.white.0.lock().unwrap() = None;
    let refusal = harness.start().expect_err("без белого сцену не начать");
    assert!(matches!(refusal, StartRefusal::WhiteUnavailable), "{refusal}");
    assert_eq!(
        harness.streams.inputs_taken.load(Ordering::SeqCst),
        0,
        "поток не тронут: отказ раньше передачи входа"
    );
    assert!(harness.copy.history().is_empty(), "копия ответа не включалась");
    assert!(
        harness.render.boundaries.lock().unwrap().is_empty(),
        "рендеру границу не слали"
    );
    *harness.white.0.lock().unwrap() = Some(fasticamera::scene_recording::SceneWhite::from_status(
        &camera_core::white::WhiteStatus::initial(),
    ));
    assert_clean_then_scene_works(&mut harness);
    harness.stop_camera();
}

#[test]
fn stream_not_ready_refuses_with_the_reason_and_leaves_no_trace() {
    let mut harness = Harness::new("not-ready");
    *harness.streams.availability.lock().unwrap() = fasticamera::scene_recording::StreamAvailability::CpuReadNotEnabled;
    let refusal = harness.start().expect_err("поток не годится");
    assert!(
        matches!(
            refusal,
            StartRefusal::StreamNotReady {
                availability: fasticamera::scene_recording::StreamAvailability::CpuReadNotEnabled,
                ..
            }
        ),
        "{refusal}"
    );
    *harness.streams.availability.lock().unwrap() = fasticamera::scene_recording::StreamAvailability::Ready;
    assert_clean_then_scene_works(&mut harness);
    harness.stop_camera();
}

#[test]
fn not_enough_free_space_refuses_and_rolls_back_the_journal_too() {
    let mut harness = Harness::new("no-space");
    harness.free_space.store(1, Ordering::SeqCst);
    let refusal = harness.start().expect_err("места нет");
    assert!(matches!(refusal, StartRefusal::Recorder(_)), "{refusal}");
    assert_eq!(
        harness.streams.fresh_consumers_attached.load(Ordering::SeqCst),
        1,
        "потребитель очереди возвращён"
    );
    harness.free_space.store(10 * 1024 * 1024 * 1024, Ordering::SeqCst);
    // Журнал прежней попытки закрыт: следующая сцена открывает свой без «уже идёт запись».
    assert_clean_then_scene_works(&mut harness);
    let reader = SceneReader::open(&harness.scene_directories()[0]).expect("читается");
    assert!(
        matches!(
            reader.facts().journal,
            Some(raw_series::scene::JournalLink::Linked { .. })
        ),
        "журнал второй сцены привязан: {:?}",
        reader.facts().journal
    );
    harness.stop_camera();
}
