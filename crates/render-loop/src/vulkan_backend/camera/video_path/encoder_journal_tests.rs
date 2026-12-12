//! Журнал «чёрного ящика» у кодера: подачи (`encoder_submit`) и потери кадров (`frame_lost`) попадают в НАСТОЯЩИЙ файл
//! журнала с теми ключами, которые реально известны кодеру. Приёмник без GPU — тот же подставной, что у тестов
//! отложенного показа.

use frame_journal::JournalSink;

use super::present_tests::{BASE, PERIOD, evicted, plan, primary, record_primary, session, session_with, stats, step};
use super::*;
use crate::vulkan_backend::camera::journal::test_probe::{JournalFile, JournalProbe};

fn journaled_stats(sink: JournalSink) -> ViewfinderStats {
    stats().with_journal(sink)
}

#[test]
fn a_queued_live_frame_is_journaled_with_its_keys_and_the_present_id_of_the_encoder() {
    let probe = JournalProbe::recording("encoder-queued");
    let (mut session, _) = session(vec![]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    let file = probe.finish();

    let submits = file.submits("queued");
    assert_eq!(submits.len(), 1, "одна запись на подачу: {:?}", file.lines);
    let record = submits[0];
    assert_eq!(record["kind"], "live");
    assert_eq!(record["seq"], 0);
    assert_eq!(JournalFile::int(record, "sensor_ns"), BASE);
    assert_eq!(JournalFile::int(record, "pts_ns"), BASE);
    assert_eq!(record["encoder_present_id"], 1, "первый номер показа кодера");
    assert!(record.get("drop_reason").is_none());
}

#[test]
fn a_front_duplicate_names_the_last_written_live_frame_and_has_no_seq() {
    let probe = JournalProbe::recording("encoder-duplicate");
    let (mut session, _) = session(vec![]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    // Дубль того же кадра на метке через период: у копии нет своего кадра, ключ — последний записанный живой.
    let mut duplicate = primary(1);
    duplicate.copy = EncoderCopy::FrontDuplicate;
    duplicate.frame = None;
    duplicate.sequence = None;
    duplicate.pts_ns = BASE + PERIOD;
    session.present_submitted(step(1), vec![duplicate], 0, &mut stats);
    let file = probe.finish();

    let submits = file.submits("queued");
    assert_eq!(submits.len(), 2);
    let record = submits[1];
    assert_eq!(record["kind"], "front_duplicate");
    assert_eq!(
        JournalFile::int(record, "sensor_ns"),
        BASE,
        "дубль называет кадр, который повторяет"
    );
    assert_eq!(JournalFile::int(record, "pts_ns"), BASE + PERIOD);
    assert!(
        record.get("seq").is_none(),
        "номера кадра у дубля нет, выдумывать его нельзя: {record}"
    );
    assert_eq!(record["encoder_present_id"], 2);
}

#[test]
fn a_busy_encoder_refuses_the_submit_and_the_refusal_is_one_dropped_record_without_a_double_count() {
    let probe = JournalProbe::recording("encoder-busy");
    let (mut session, _) = session_with(vec![], true);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 3);
    assert!(
        record_primary(&mut session, 0, 3, &mut stats).is_none(),
        "занятый кодер копию не принял"
    );
    let file = probe.finish();

    let dropped = file.submits("dropped");
    assert_eq!(dropped.len(), 1, "{:?}", file.lines);
    assert_eq!(dropped[0]["drop_reason"], "encoder_busy");
    assert_eq!(dropped[0]["seq"], 3);
    assert_eq!(JournalFile::int(dropped[0], "sensor_ns"), BASE + 3 * PERIOD);
    assert!(
        dropped[0].get("encoder_present_id").is_none(),
        "отвергнутая подача номера показа не получает"
    );
    assert!(file.submits("queued").is_empty());
    assert!(
        file.events("frame_lost").is_empty(),
        "потеря кадра кодера описана самой подачей, второй записью она не дублируется"
    );
}

#[test]
fn a_failed_present_journals_the_lost_frame_as_an_encoder_error_with_its_file_time_and_seq() {
    let probe = JournalProbe::recording("encoder-error");
    let (mut session, _) = session(vec![1]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    session.present_finished_steps(|_| true, &mut stats);
    let file = probe.finish();

    let lost = file.events("frame_lost");
    assert_eq!(lost.len(), 1, "{:?}", file.lines);
    assert_eq!(lost[0]["reason"], "encoder_error");
    assert_eq!(JournalFile::int(lost[0], "pts_ns"), BASE);
    assert_eq!(lost[0]["seq"], 0);
    assert!(
        lost[0].get("sensor_ns").is_none(),
        "метки сенсора кодер здесь не знает: {}",
        lost[0]
    );
}

#[test]
fn a_step_that_never_reached_the_queue_fails_the_recording_once_and_journals_no_submit() {
    let probe = JournalProbe::recording("encoder-not-submitted");
    let (mut session, _) = session(vec![]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    session.on_step_not_submitted(vec![primary(0), primary(1)], &mut stats);
    let file = probe.finish();

    assert_eq!(
        file.events("frame_lost").len(),
        1,
        "сбой записи — одно событие, а не по копии"
    );
    assert!(
        file.of_kind("encoder_submit").is_empty(),
        "подач не было: сабмит шага не принят"
    );
}

#[test]
fn an_evicted_frame_is_journaled_by_its_sensor_time_and_the_reason_follows_the_encoder_state() {
    let probe = JournalProbe::recording("encoder-evicted");
    // Кодер не отдаёт картинку: вытеснение — «кодер занят».
    let (mut waiting, _) = session_with(vec![], true);
    // Кодер свободен: вытеснение — переполнение очереди рендера.
    let (mut free, _) = session_with(vec![], false);
    let mut stats = journaled_stats(probe.sink());
    waiting.note_camera_frame_arrived();
    assert_eq!(waiting.reserve_image(0), ImageReservation::WaitForImage);
    free.note_camera_frame_arrived();
    waiting.note_frame_evicted_from_queue(evicted(BASE + PERIOD, 0), &mut stats);
    free.note_frame_evicted_from_queue(evicted(BASE + 2 * PERIOD, 0), &mut stats);
    // Кадр до границы старта записи потерей файла не считается и в журнал не идёт.
    free.note_frame_evicted_from_queue(evicted(BASE - PERIOD, 0), &mut stats);
    // Потери камеры, которые нёс вытесненный кадр, журналом render-loop НЕ отдаются (их владелец — raw-frame-stream).
    free.note_frame_evicted_from_queue(evicted(BASE + 3 * PERIOD, 4), &mut stats);
    let file = probe.finish();

    let lost = file.events("frame_lost");
    let summary: Vec<(String, i64)> = lost
        .iter()
        .map(|record| {
            (
                record["reason"].as_str().expect("причина").to_owned(),
                JournalFile::int(record, "sensor_ns"),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("encoder_busy".to_owned(), BASE + PERIOD),
            ("queue_overflow".to_owned(), BASE + 2 * PERIOD),
            ("queue_overflow".to_owned(), BASE + 3 * PERIOD),
        ],
        "{:?}",
        file.lines
    );
    assert!(
        lost.iter()
            .all(|record| record["reason"] != "camera_lost" && record.get("seq").is_none()),
        "ни потери камеры, ни выдуманного seq"
    );
}
