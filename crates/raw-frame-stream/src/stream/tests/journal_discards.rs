//! Событие журнала `frame_discarded` со стороны очереди видоискателя (sim-04d): кадр, который уже записан как
//! `camera_frame`, но выброшен очередью до того, как рендер его забрал, получает своё имя, а не только счётчик.
//!
//! Журнал настоящий (`JournalService` во временном каталоге), проверяется то, что легло в файл: номер и метка
//! сенсора каждого названного кадра, причина, порядок строк, отсутствие лишних названий.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use camera_contract::geometry::PixelSize;
use camera_contract::raw_format::RawFormat;
use frame_journal::JournalSink;
use serde_json::Value;

use super::jitter_buffer::{arrive, tick};
use super::journal::{RecordingJournal, TempDirectory, lines_of_kind};
use super::support::{Rig, jitter_buffer_config, latest_wins_config, passport, queue_only, result_for};
use crate::config::{RawFrameStreamConfig, VideoQueueDemand};
use crate::pool::VideoPoolDemand;
use crate::stream::journal::tests_probe;
use crate::stream::{StandbyBegin, StandbyPromotion, StreamEpoch, ViewfinderPoll};
use crate::viewfinder_pacing::ViewfinderPacing;

/// Одно названное событие `frame_discarded`: номер, метка сенсора, место и причина.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Discard {
    seq: u64,
    sensor_ns: i64,
    place: String,
    cause: String,
}

/// Все события `frame_discarded` файла в порядке строк.
fn discards_of(lines: &[Value]) -> Vec<Discard> {
    lines_of_kind(lines, "event")
        .into_iter()
        .filter(|line| line["event"] == "frame_discarded")
        .map(|line| Discard {
            seq: line["seq"].as_u64().expect("seq"),
            sensor_ns: line["sensor_ns"].as_i64().expect("sensor_ns"),
            place: line["place"].as_str().expect("place").to_owned(),
            cause: line["cause"].as_str().expect("cause").to_owned(),
        })
        .collect()
}

/// Все события `frame_skipped` файла в порядке строк: номер, метка сенсора, причина.
fn skips_of(lines: &[Value]) -> Vec<(u64, i64, String)> {
    lines_of_kind(lines, "event")
        .into_iter()
        .filter(|line| line["event"] == "frame_skipped")
        .map(|line| {
            (
                line["seq"].as_u64().expect("seq"),
                line["sensor_ns"].as_i64().expect("sensor_ns"),
                line["reason"].as_str().expect("reason").to_owned(),
            )
        })
        .collect()
}

/// Метки сенсора записей `camera_frame` в порядке строк.
fn camera_frame_stamps(lines: &[Value]) -> Vec<i64> {
    lines_of_kind(lines, "camera_frame")
        .into_iter()
        .map(|line| line["sensor_ns"].as_i64().expect("sensor_ns"))
        .collect()
}

/// Метки названных кадров (сравнение с ожидаемым списком).
fn stamps_of(discards: &[Discard]) -> Vec<i64> {
    discards.iter().map(|discard| discard.sensor_ns).collect()
}

/// Видоискатель `EveryFrame` с очередью в два кадра (как у фото-буфера) и кольцом снимков: кадр лежит и в очереди, и в
/// кольце, чтобы видеть, что название приходит от очереди видоискателя ровно один раз.
fn every_frame_rig_with_ring() -> Rig {
    let rig = Rig::new(RawFrameStreamConfig {
        snapshot_ring_budget_bytes: 3 * 15_728_640,
        ..jitter_buffer_config()
    });
    rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame);
    rig
}

/// Видоискатель `EveryFrame` с глубокой очередью видеопути (6 кадров), без кольца.
fn deep_every_frame_rig() -> Rig {
    let mut config = jitter_buffer_config();
    config.video_queue_depth_frames = 6;
    let mut rig = Rig::new(config);
    rig.stream
        .set_video_pool_demand(VideoPoolDemand {
            queue: VideoQueueDemand::VideoDepth,
            ..VideoPoolDemand::default()
        })
        .expect("в пределах");
    // Глубина очереди фиксируется вместе с потоком: поток начинается заново уже с заказом.
    rig.restart();
    rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame);
    rig
}

/// Тёплая эпоха второй камеры.
fn begin_standby(rig: &Rig) -> StreamEpoch {
    let passport = Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072)));
    match rig.producer.begin_standby_stream(passport) {
        StandbyBegin::Started(start) => start.epoch,
        other => panic!("тёплая эпоха должна начаться, а не {other:?}"),
    }
}

/// Результат и кадр одной метки на заданной эпохе (кадр публикуется сразу, пара замыкается).
fn arrive_on(rig: &Rig, epoch: StreamEpoch, timestamp: i64) {
    rig.producer
        .offer_capture_result(epoch, result_for(timestamp), rig.at(0));
    rig.producer.offer_frame(epoch, rig.frame(timestamp), rig.at(0));
}

/// Забирает кадр видоискателя без возврата рендером: метка и лизинг (чтобы держать буфер, пока нужно).
fn take_stamp(rig: &Rig) -> Option<i64> {
    match rig.stream.viewfinder().poll_for_vsync(rig.at(0)) {
        ViewfinderPoll::NewFrame(lease) => {
            let timestamp = lease.passport().sensor_timestamp.as_nanos();
            lease.release_unused();
            Some(timestamp)
        }
        ViewfinderPoll::NoNewFrame | ViewfinderPoll::StreamInactive => None,
    }
}

#[test]
fn a_standby_exchange_names_each_untaken_frame_once_even_when_it_also_sits_in_ring_and_lossless_queue() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = every_frame_rig_with_ring();
    rig.stream.attach_journal(journal.sink());
    let lossless = rig.stream.attach_lossless_consumer(queue_only(4));
    lossless.start_receiving();
    let standby = begin_standby(&rig);

    // 1_000 забран рендером; 2_000 и 3_000 лежат в очереди, в кольце и в очереди без потерь; 4_000 ждёт пару.
    arrive(&rig, 1_000);
    assert_eq!(tick(&rig), Some(1_000));
    arrive(&rig, 2_000);
    arrive(&rig, 3_000);
    rig.offer_frame(4_000, 0);

    let promotion = rig.producer.promote_standby(standby);
    assert!(matches!(promotion, StandbyPromotion::Promoted { .. }));
    let lines = journal.finish();

    let discards = discards_of(&lines);
    assert_eq!(
        discards,
        [2_000, 3_000]
            .into_iter()
            .zip([1, 2])
            .map(|(sensor_ns, seq)| Discard {
                seq,
                sensor_ns,
                place: "viewfinder_queue".to_owned(),
                cause: "stream_exchanged".to_owned(),
            })
            .collect::<Vec<_>>(),
        "названы ровно непоказанные кадры очереди, по номерам; забранный и ждущий пару не названы"
    );
    assert_eq!(
        camera_frame_stamps(&lines),
        [1_000, 2_000, 3_000],
        "ждущий пару кадр записи camera_frame не имеет"
    );
}

#[test]
fn each_named_frame_follows_its_own_camera_frame_record_and_numbers_ascend() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = every_frame_rig_with_ring();
    rig.stream.attach_journal(journal.sink());
    let standby = begin_standby(&rig);
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);

    rig.producer.promote_standby(standby);
    let lines = journal.finish();

    let position_of = |kind_filter: &dyn Fn(&Value) -> bool| lines.iter().position(kind_filter);
    let mut previous_seq = None;
    for discard in discards_of(&lines) {
        let frame_at = position_of(&|line| line["k"] == "camera_frame" && line["seq"] == discard.seq)
            .expect("camera_frame названного кадра есть");
        let discard_at = position_of(&|line| line["event"] == "frame_discarded" && line["seq"] == discard.seq)
            .expect("название есть");
        assert!(frame_at < discard_at, "название кадра идёт ПОСЛЕ его camera_frame");
        assert!(
            previous_seq.is_none_or(|previous| previous < discard.seq),
            "номера названных кадров возрастают"
        );
        previous_seq = Some(discard.seq);
    }
    assert_eq!(previous_seq, Some(1), "названы оба кадра очереди");
}

#[test]
fn ending_the_stream_names_the_unshown_frames_as_stream_ended() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = every_frame_rig_with_ring();
    rig.stream.attach_journal(journal.sink());
    arrive(&rig, 1_000);
    assert_eq!(tick(&rig), Some(1_000));
    arrive(&rig, 2_000);
    arrive(&rig, 3_000);

    rig.producer.end_stream(rig.epoch);
    let lines = journal.finish();

    let discards = discards_of(&lines);
    assert_eq!(stamps_of(&discards), [2_000, 3_000], "забранный 1_000 не назван");
    assert!(
        discards
            .iter()
            .all(|discard| discard.cause == "stream_ended" && discard.place == "viewfinder_queue"),
        "причина и место: {discards:?}"
    );
}

#[test]
fn beginning_a_stream_on_top_of_a_running_one_names_the_leftovers_as_stream_ended() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let mut rig = every_frame_rig_with_ring();
    rig.stream.attach_journal(journal.sink());
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);

    rig.restart();
    let lines = journal.finish();

    let discards = discards_of(&lines);
    assert_eq!(stamps_of(&discards), [1_000, 2_000]);
    assert!(discards.iter().all(|discard| discard.cause == "stream_ended"));
}

#[test]
fn photo_viewfinder_names_its_single_unshown_frame_at_stream_end_but_not_the_routine_replacements() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = Rig::new(latest_wins_config());
    rig.stream.attach_journal(journal.sink());
    // Три кадра подряд без опроса: 1_000 и 2_000 вытеснены более новым (обычная работа `LatestWins`), 3_000 лежит.
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    arrive(&rig, 3_000);
    assert_eq!(rig.stream.counters().dropped_superseded, 2);

    rig.producer.end_stream(rig.epoch);
    let lines = journal.finish();

    assert_eq!(
        stamps_of(&discards_of(&lines)),
        [3_000],
        "замещённые кадры тихие, последний непоказанный назван один раз"
    );
    assert_eq!(discards_of(&lines)[0].cause, "stream_ended");
    // Замещённые названы намеренным пропуском с полным ключом, каждый один раз.
    assert_eq!(
        skips_of(&lines),
        [(0, 1_000, "superseded".to_owned()), (1, 2_000, "superseded".to_owned())]
    );
}

#[test]
fn a_jitter_buffer_overflow_names_the_dropped_frame_as_a_skip() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = Rig::new(jitter_buffer_config());
    rig.stream.attach_journal(journal.sink());
    // Ни одного опроса: буфер растёт до своей глубины и дальше отпускает старейший.
    for index in 1..=8 {
        arrive(&rig, index * 1_000);
    }
    let overflow = rig.stream.counters().dropped_jitter_overflow;
    assert!(overflow > 0, "стенд обязан переполнить буфер");

    let lines = journal.finish();

    let expected: Vec<(u64, i64, String)> = (0..overflow)
        .map(|seq| {
            let stamp = i64::try_from(seq + 1).expect("метка") * 1_000;
            (seq, stamp, "jitter_overflow".to_owned())
        })
        .collect();
    assert_eq!(
        skips_of(&lines),
        expected,
        "каждый выброшенный назван, оставшиеся — нет"
    );
    assert_eq!(discards_of(&lines), [], "это пропуск, а не выброс");
}

/// Кадр A без результата ждёт пару; кадр B публикуется и забирается рендером; результат A приходит после этого, и A
/// публикуется позже уже показанного более нового кадра.
fn publish_one_frame_late(rig: &Rig) {
    rig.offer_frame(1_000, 0);
    arrive(rig, 2_000);
    assert_eq!(take_stamp(rig), Some(2_000), "новый кадр уже забран рендером");
    rig.offer_result(1_000, 0);
}

#[test]
fn a_frame_published_after_a_newer_one_was_taken_is_named_published_late_in_every_frame() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = every_frame_rig_with_ring();
    rig.stream.attach_journal(journal.sink());

    publish_one_frame_late(&rig);
    let lines = journal.finish();

    assert_eq!(rig.stream.counters().dropped_superseded, 1, "счётчик прежний");
    assert_eq!(
        discards_of(&lines),
        [Discard {
            seq: 0,
            sensor_ns: 1_000,
            place: "viewfinder_queue".to_owned(),
            cause: "published_late".to_owned(),
        }]
    );
    assert_eq!(
        camera_frame_stamps(&lines),
        [2_000, 1_000],
        "camera_frame опоздавшего кадра записан раньше его названия"
    );
}

#[test]
fn a_late_publication_in_the_photo_viewfinders_is_a_skip_and_not_a_discard() {
    for (name, rig) in [
        ("LatestWins", Rig::new(latest_wins_config())),
        ("JitterBuffer", Rig::new(jitter_buffer_config())),
    ] {
        let directory = TempDirectory::new();
        let journal = RecordingJournal::start(&directory);
        rig.stream.attach_journal(journal.sink());

        rig.offer_frame(1_000, 0);
        arrive(&rig, 2_000);
        // Буфер с запасом отдаёт кадр только после набора запаса; добираем до выдачи.
        let mut taken = None;
        for _ in 0..4 {
            taken = take_stamp(&rig);
            if taken.is_some() {
                break;
            }
            arrive(&rig, 3_000 + rig.stream.counters().frames_published as i64);
        }
        assert!(taken.is_some(), "{name}: рендер забрал кадр");
        rig.offer_result(1_000, 0);
        let lines = journal.finish();

        assert!(
            rig.stream.counters().dropped_superseded >= 1,
            "{name}: опоздавший кадр отпущен как вытесненный"
        );
        assert_eq!(discards_of(&lines), [], "{name}: в фото-видоискателе выбросов нет");
        assert!(
            skips_of(&lines).contains(&(0, 1_000, "superseded".to_owned())),
            "{name}: опоздавший кадр назван пропуском: {:?}",
            skips_of(&lines)
        );
    }
}

#[test]
fn a_disabled_journal_collects_nothing_and_leaves_the_counters_alone() {
    let directory = TempDirectory::new();
    // Служба создана и отдаёт приёмник, но запись не начата: журнал выключен.
    let idle = RecordingJournal::start(&directory);
    let sink: JournalSink = idle.sink();
    let finished = idle.finish();
    assert!(finished.iter().all(|line| line["event"] != "frame_discarded"));

    let emissions = Rc::new(RefCell::new(0_u32));
    let counted = Rc::clone(&emissions);
    tests_probe::install(move || *counted.borrow_mut() += 1);

    let with_sink = every_frame_rig_with_ring();
    with_sink.stream.attach_journal(sink);
    let without_sink = every_frame_rig_with_ring();
    for rig in [&with_sink, &without_sink] {
        let standby = begin_standby(rig);
        publish_one_frame_late(rig);
        arrive_on(rig, rig.epoch, 5_000);
        rig.producer.promote_standby(standby);
        rig.producer.end_stream(standby);
    }

    assert_eq!(*emissions.borrow(), 0, "выключенный журнал не собирает ни одной записи");
    assert_eq!(
        with_sink.stream.counters(),
        without_sink.stream.counters(),
        "счётчики те же, что без журнала"
    );
    assert!(with_sink.stream.counters().dropped_superseded >= 1);
    assert!(with_sink.stream.counters().viewfinder_flushed >= 1);
}

#[test]
fn a_disabled_collection_keeps_no_discard_record_and_an_enabled_one_keeps_exactly_one() {
    use frame_journal::LayerSet;
    use frame_journal::record::FrameDiscardCause;

    use crate::stream::deferred::Deferred;
    use crate::stream::journal::JournalCollection;

    let rig = Rig::new(latest_wins_config());
    arrive(&rig, 1_000);
    let ViewfinderPoll::NewFrame(lease) = rig.stream.viewfinder().poll_for_vsync(rig.at(0)) else {
        panic!("кадр должен быть в очереди");
    };

    let mut disabled = Deferred::collecting_journal(JournalCollection::Disabled);
    disabled
        .journal_mut()
        .note_viewfinder_frame_discarded(lease.passport(), FrameDiscardCause::StreamEnded);
    assert_eq!(disabled.journal_mut().pending_base_records(), 0, "ничего не собрано");

    let mut enabled = Deferred::collecting_journal(JournalCollection::Enabled {
        layers: LayerSet::empty(),
    });
    enabled
        .journal_mut()
        .note_viewfinder_frame_discarded(lease.passport(), FrameDiscardCause::StreamEnded);
    assert_eq!(enabled.journal_mut().pending_base_records(), 1, "одна запись на кадр");
    lease.release_unused();
}

#[test]
fn naming_changes_neither_counters_nor_buffer_release_nor_the_queue_order() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let named = every_frame_rig_with_ring();
    named.stream.attach_journal(journal.sink());
    let silent = every_frame_rig_with_ring();

    for rig in [&named, &silent] {
        let standby = begin_standby(rig);
        publish_one_frame_late(rig);
        arrive(rig, 5_000);
        arrive(rig, 6_000);
        rig.producer.promote_standby(standby);
    }
    drop(journal.finish());

    assert_eq!(named.stream.counters(), silent.stream.counters());
    for buffer in [1_000, 2_000, 5_000, 6_000] {
        assert_eq!(named.log.is_returned(buffer), silent.log.is_returned(buffer));
    }
    assert!(named.log.duplicate_returns().is_empty());
}

/// Метки сенсора, которые рендер увидел как вытесненные переполнением очереди (его собственный `frame_lost`).
fn overflowed_stamps(rig: &Rig) -> Vec<i64> {
    rig.stream
        .viewfinder()
        .take_queue_state()
        .overflowed
        .iter()
        .map(|frame| frame.sensor_timestamp_ns)
        .collect()
}

#[test]
fn every_recorded_frame_is_taken_discarded_or_overflowed_in_a_mixed_scenario() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = deep_every_frame_rig();
    rig.stream.attach_journal(journal.sink());
    let standby = begin_standby(&rig);

    let mut taken = Vec::new();
    let mut overflowed = Vec::new();

    // Фаза 1 (камера A): запоздавший кадр, переполнение, забор, обмен.
    rig.offer_frame(1_000, 0); // ждёт пару: опубликуется позже уже «опоздавшим»
    for stamp in 2_000..=2_009 {
        arrive(&rig, stamp); // 10 кадров в очередь на 6 мест: 4 вытеснены переполнением
    }
    overflowed.extend(overflowed_stamps(&rig));
    for _ in 0..3 {
        taken.extend(take_stamp(&rig)); // рендер забирает три кадра
    }
    rig.offer_result(1_000, 0); // кадр 1_000 публикуется позже забранных: опоздавший
    arrive(&rig, 2_010);
    arrive(&rig, 2_011);
    rig.producer.promote_standby(standby); // три-четыре непоказанных кадра ушли обменом
    overflowed.extend(overflowed_stamps(&rig));

    // Фаза 2 (камера B, ставшая показываемой): забор, начало потока поверх, конец потока.
    arrive_on(&rig, standby, 3_000);
    arrive_on(&rig, standby, 3_001);
    taken.extend(take_stamp(&rig));
    // Ещё одно ожидание пары у показываемой эпохи: записи camera_frame у него нет, названным оно быть не должно.
    rig.producer.offer_frame(standby, rig.frame(3_999), rig.at(0));
    rig.producer.end_stream(standby); // конец потока: остаток очереди

    let lines = journal.finish();
    let discards = discards_of(&lines);

    let recorded: std::collections::BTreeSet<i64> = camera_frame_stamps(&lines).into_iter().collect();
    let accounted: std::collections::BTreeSet<i64> = taken
        .iter()
        .chain(&overflowed)
        .copied()
        .chain(stamps_of(&discards))
        .collect();
    assert_eq!(
        recorded, accounted,
        "camera_frame = забранные + вытесненные + названные"
    );
    let named_stamps = stamps_of(&discards);
    let unique_named: std::collections::BTreeSet<i64> = named_stamps.iter().copied().collect();
    assert_eq!(
        unique_named.len(),
        named_stamps.len(),
        "каждый кадр назван не больше раза"
    );
    for stamp in &taken {
        assert!(
            !named_stamps.contains(stamp),
            "забранный рендером кадр {stamp} не назван"
        );
    }
    for stamp in &overflowed {
        assert!(
            !named_stamps.contains(stamp),
            "вытесненный переполнением {stamp} назван рендером, не здесь"
        );
    }
    assert!(
        discards.iter().any(|discard| discard.cause == "published_late"),
        "в сценарии есть опоздавший кадр: {discards:?}"
    );
    assert!(discards.iter().any(|discard| discard.cause == "stream_exchanged"));
    assert!(discards.iter().any(|discard| discard.cause == "stream_ended"));
    assert!(!overflowed.is_empty(), "в сценарии есть переполнение");
}
