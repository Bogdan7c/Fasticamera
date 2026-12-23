//! Журнал «чёрного ящика» у кодера: подачи (`encoder_submit`) и потери кадров (`frame_lost`) попадают в НАСТОЯЩИЙ файл
//! журнала с теми ключами, которые реально известны кодеру. Приёмник без GPU — тот же подставной, что у тестов
//! отложенного показа.

use frame_journal::JournalSink;

use super::present_tests::{
    BASE, PERIOD, evicted, evicted_sequence, plan, primary, record_primary, session, session_with, stats, step,
};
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
    assert_eq!(
        JournalFile::int(lost[0], "sensor_ns"),
        BASE,
        "метка сенсора своего кадра рядом с номером"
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
    // Кадр до границы старта записи потерей файла не считается, но в журнале назван: до обработки он не дошёл.
    free.note_frame_evicted_from_queue(evicted(BASE - PERIOD, 0), &mut stats);
    // Потери камеры, которые нёс вытесненный кадр, журналом render-loop НЕ отдаются (их владелец — raw-frame-stream).
    free.note_frame_evicted_from_queue(evicted(BASE + 3 * PERIOD, 4), &mut stats);
    let file = probe.finish();

    let lost = file.events("frame_lost");
    let summary: Vec<(String, u64, i64)> = lost
        .iter()
        .map(|record| {
            (
                record["reason"].as_str().expect("причина").to_owned(),
                record["seq"].as_u64().expect("номер кадра"),
                JournalFile::int(record, "sensor_ns"),
            )
        })
        .collect();
    let expected = |reason: &str, sensor_ns: i64| (reason.to_owned(), evicted_sequence(sensor_ns), sensor_ns);
    assert_eq!(
        summary,
        vec![
            expected("encoder_busy", BASE + PERIOD),
            expected("queue_overflow", BASE + 2 * PERIOD),
            expected("queue_overflow", BASE - PERIOD),
            expected("queue_overflow", BASE + 3 * PERIOD),
        ],
        "{:?}",
        file.lines
    );
    assert!(
        lost.iter().all(|record| record["reason"] != "camera_lost"),
        "потерю камеры render-loop не пишет"
    );
}

// ---- слой «Скорость и кодер»: показ кадра кодеру (`encoder_present`) ----

use frame_journal::{JournalLayer, LayerSet};

/// Журнал с включённым слоем «Скорость и кодер» (сетка сводок не важна).
fn speed_probe(label: &str) -> JournalProbe {
    JournalProbe::recording_with_layers(label, LayerSet::empty().with(JournalLayer::SpeedEncoder), 4)
}

/// Метка записи журнала `t` (момент отдачи, BOOTTIME).
fn stamp(record: &serde_json::Value) -> u64 {
    record["t"].as_u64().expect("у записи есть время отдачи")
}

#[test]
fn every_queued_submit_gets_exactly_one_present_record_with_the_key_of_its_submit() {
    let probe = speed_probe("encoder-present-keys");
    let (mut session, _) = session(vec![]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    // Дубль без своего кадра: ключ берётся у правил кормления ПРИ ПОДАЧЕ и доезжает до показа вместе с картинкой.
    let mut duplicate = primary(1);
    duplicate.copy = EncoderCopy::FrontDuplicate;
    duplicate.frame = None;
    duplicate.sequence = None;
    duplicate.pts_ns = BASE + PERIOD;
    session.present_submitted(step(1), vec![duplicate], 0, &mut stats);
    session.present_finished_steps(|_| true, &mut stats);
    let file = probe.finish();

    let submits = file.submits("queued");
    let presents = file.of_kind("encoder_present");
    assert_eq!(submits.len(), 2);
    assert_eq!(presents.len(), 2, "по показу на подачу: {:?}", file.lines);
    for (submit, present) in submits.iter().zip(&presents) {
        assert_eq!(present["pts_ns"], submit["pts_ns"], "ключ связи — метка файла");
        assert_eq!(present["present_id"], submit["encoder_present_id"]);
        assert_eq!(present["kind"], submit["kind"]);
        assert_eq!(present["sensor_ns"], submit["sensor_ns"]);
        assert_eq!(
            present["seq"], submit["seq"],
            "и номер кадра (или его отсутствие у дубля)"
        );
        assert_eq!(present["outcome"], "presented");
        assert!(
            stamp(present) >= stamp(submit),
            "показ не раньше подачи: {present} против {submit}"
        );
    }
    assert!(
        presents[1].get("seq").is_none(),
        "у дубля номера кадра нет и не выдумывается"
    );
    // Сколько ещё ждёт показа ПОСЛЕ этого показа: у первого остался второй, у последнего — никого.
    assert_eq!(
        [
            presents[0]["in_flight_after"].as_u64(),
            presents[1]["in_flight_after"].as_u64()
        ],
        [Some(1), Some(0)]
    );
}

#[test]
fn the_present_call_duration_of_the_journal_is_the_very_number_of_the_diagnostics_histogram() {
    let probe = speed_probe("encoder-present-e21");
    let (session, _) = session(vec![]);
    let timing = Arc::new(PathTimingRecorder::default());
    let mut session = session.with_timing(Arc::clone(&timing));
    let mut stats = journaled_stats(probe.sink());
    for number in 0..20 {
        plan(&mut session, number);
        session.present_submitted(step(0), vec![primary(number)], 0, &mut stats);
        session.present_finished_steps(|_| true, &mut stats);
    }
    let file = probe.finish();

    let calls: Vec<u64> = file
        .of_kind("encoder_present")
        .iter()
        .map(|record| record["present_call_ns"].as_u64().expect("длительность вызова"))
        .collect();
    let measured = timing.snapshot().encoder.queue_present;
    assert_eq!(
        u64::try_from(calls.len()).expect("число записей"),
        measured.samples,
        "столько же замеров, сколько записей"
    );
    assert_eq!(
        Duration::from_nanos(calls.iter().copied().max().expect("записи есть")),
        measured.max,
        "максимум один и тот же"
    );
    // Среднее гистограммы — точная сумма нс, делённая нацело на число замеров: если хоть один показ журнала измерен
    // вторым чтением часов, сумма разойдётся и среднее не совпадёт (а не только максимум).
    let total: u64 = calls.iter().sum();
    assert_eq!(
        measured.mean,
        Duration::from_nanos(total / measured.samples),
        "сумма журнала = сумма гистограммы (E21)"
    );
}

#[test]
fn a_busy_encoder_gives_a_dropped_submit_and_no_present_record_at_all() {
    let probe = speed_probe("encoder-present-busy");
    let (mut session, _) = session_with(vec![], true);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    assert!(record_primary(&mut session, 0, 0, &mut stats).is_none());
    session.present_finished_steps(|_| true, &mut stats);
    let file = probe.finish();

    assert_eq!(file.submits("dropped").len(), 1);
    assert!(
        file.of_kind("encoder_present").is_empty(),
        "у отвергнутой подачи показа нет: {:?}",
        file.lines
    );
}

#[test]
fn a_failed_present_is_one_failed_record_and_the_frames_behind_it_are_explicitly_failed_without_a_call() {
    let probe = speed_probe("encoder-present-failed");
    let (mut session, log) = session(vec![1]);
    let mut stats = journaled_stats(probe.sink());
    for number in 0..3 {
        plan(&mut session, number);
        session.present_submitted(
            step(usize::try_from(number).expect("номер")),
            vec![primary(number)],
            0,
            &mut stats,
        );
    }
    session.present_finished_steps(|_| true, &mut stats);
    let file = probe.finish();

    assert_eq!(
        log.lock().expect("журнал приёмника").presented.len(),
        1,
        "после сбоя приёмник не вызывается"
    );
    let presents = file.of_kind("encoder_present");
    assert_eq!(
        presents.len(),
        3,
        "по записи на каждую принятую подачу: {:?}",
        file.lines
    );
    assert!(
        presents.iter().all(|record| record["outcome"] == "failed"),
        "{presents:?}"
    );
    assert!(
        presents[0]["present_call_ns"].as_u64().is_some(),
        "первый показ вызывался и отказал"
    );
    assert_eq!(
        [
            presents[1]["present_call_ns"].as_u64(),
            presents[2]["present_call_ns"].as_u64()
        ],
        [Some(0), Some(0)],
        "показы после сбоя не пробовали: нуль, а не выдуманная длительность"
    );
}

#[test]
fn closing_while_the_gpu_is_busy_journals_every_unshown_picture_as_failed() {
    let probe = speed_probe("encoder-present-close");
    let (mut session, log) = session(vec![]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    plan(&mut session, 1);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    session.present_submitted(step(1), vec![primary(1)], 0, &mut stats);
    session.close(false, &mut stats);
    let file = probe.finish();

    assert!(
        log.lock().expect("журнал приёмника").presented.is_empty(),
        "GPU занят — ничего не показано"
    );
    let presents = file.of_kind("encoder_present");
    assert_eq!(
        presents.len(),
        2,
        "каждая подача закрыта явной записью: {:?}",
        file.lines
    );
    assert!(
        presents
            .iter()
            .all(|record| record["outcome"] == "failed" && record["present_call_ns"] == 0)
    );
}

#[test]
fn with_the_layer_off_the_base_submits_stay_and_no_present_records_appear() {
    let probe = JournalProbe::recording("encoder-present-layer-off");
    let (mut session, _) = session(vec![]);
    let mut stats = journaled_stats(probe.sink());
    plan(&mut session, 0);
    session.present_submitted(step(0), vec![primary(0)], 0, &mut stats);
    session.present_finished_steps(|_| true, &mut stats);
    let file = probe.finish();

    assert_eq!(file.submits("queued").len(), 1, "основа на месте");
    assert!(file.of_kind("encoder_present").is_empty());
}
