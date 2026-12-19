//! Потребитель «ни одного молча»: приём вкл/выкл, ожидание без опроса, прерывание потока,
//! отключение и план пула. Тесты идут через публичные ручки и проверяют, что дошло до потребителя
//! и что вернулось камере.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_contract::raw_format::RawFormat;

use super::support::{Rig, latest_wins_config, passport, queue_only, take_queued_frame};
use crate::RawFrameLease;
use crate::stream::{
    DefectReason, DiscardedFrames, LosslessFrames, LosslessPoll, LosslessQueuePlan, RawFrameStream, StandbyBegin,
    StandbyPromotion, StreamInterruption, StreamInterruptionCause, ViewfinderPoll,
};

/// Запас, который гарантированно больше любого честного времени доставки в тестах.
const GENEROUS_WAIT: Duration = Duration::from_secs(20);
/// Пауза публикатора: к её концу ожидающий поток уже уснул на `Condvar`.
const PUBLISHER_DELAY: Duration = Duration::from_millis(50);

fn two() -> NonZeroUsize {
    NonZeroUsize::new(2).expect("2 > 0")
}

/// Кадр сразу со своим результатом: публикуется немедленно.
fn publish_paired(rig: &Rig, timestamp: i64) {
    rig.offer_result(timestamp, 0);
    rig.offer_frame(timestamp, 0);
}

/// Стенд с подключённым потребителем, включённым приёмом и пулом, уже учитывающим его очередь.
fn rig_with_receiving_consumer(plan: LosslessQueuePlan) -> (Rig, LosslessFrames) {
    let mut rig = Rig::new(latest_wins_config());
    let consumer = rig.stream.attach_lossless_consumer(plan);
    rig.restart();
    consumer.start_receiving();
    (rig, consumer)
}

fn expect_interruption(consumer: &LosslessFrames) -> StreamInterruption {
    match consumer.wait_next(Duration::ZERO) {
        LosslessPoll::Interrupted(interruption) => interruption,
        other => panic!("ожидалось прерывание потока, пришло {other:?}"),
    }
}

fn timestamp_of(lease: &RawFrameLease) -> i64 {
    lease.passport().sensor_timestamp.as_nanos()
}

/// Запускает `publisher` в потоке, который стартует после сигнала и делает паузу: за это время
/// вызывающий успевает уснуть в `wait_next`. Возвращает, сколько ждал `wait_next`.
fn wait_while_another_thread_acts(
    consumer: &LosslessFrames,
    publisher: impl FnOnce() + Send,
) -> (LosslessPoll, Duration) {
    let (go_sender, go_receiver) = mpsc::channel::<()>();
    thread::scope(|scope| {
        scope.spawn(move || {
            go_receiver.recv().expect("сигнал старта");
            thread::sleep(PUBLISHER_DELAY);
            publisher();
        });
        go_sender.send(()).expect("публикатор жив");
        let started = Instant::now();
        let poll = consumer.wait_next(GENEROUS_WAIT);
        (poll, started.elapsed())
    })
}

#[test]
fn receiving_is_off_after_attach_so_frames_skip_the_queue_without_defects_and_the_viewfinder_still_gets_them() {
    let (mut rig, consumer) = {
        let mut rig = Rig::new(latest_wins_config());
        let consumer = rig.stream.attach_lossless_consumer(queue_only(1));
        rig.restart();
        (rig, consumer)
    };
    assert!(!consumer.is_receiving());

    for timestamp in [1_000, 2_000, 3_000] {
        publish_paired(&rig, timestamp);
    }

    assert!(matches!(consumer.wait_next(Duration::ZERO), LosslessPoll::NotReceiving));
    assert!(consumer.drain_defects().is_empty(), "выключенный приём брака не копит");
    let counters = rig.stream.counters();
    assert_eq!((counters.lossless_frames_queued, counters.lossless_defects), (0, 0));
    let ViewfinderPoll::NewFrame(lease) = rig.stream.viewfinder().poll_for_vsync(rig.at(0)) else {
        panic!("видоискатель обязан получать кадры при выключенном приёме");
    };
    assert_eq!(timestamp_of(&lease), 3_000);
    lease.release_unused();
    // Буферы 1000 и 2000 вытеснены видоискателем и ушли камере; очередь их не держала.
    assert_eq!(rig.stream.counters().frames_returned, 3);
    rig.restart();
}

#[test]
fn receiving_on_queues_every_frame_in_order() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(8));

    for timestamp in [1_000, 2_000, 3_000, 4_000] {
        publish_paired(&rig, timestamp);
    }

    let mut taken = Vec::new();
    while let Some(lease) = take_queued_frame(&consumer) {
        taken.push(lease);
    }
    let order: Vec<i64> = taken.iter().map(timestamp_of).collect();
    assert_eq!(order, [1_000, 2_000, 3_000, 4_000]);
    assert_eq!(rig.stream.counters().lossless_frames_queued, 4);
    assert!(consumer.drain_defects().is_empty());
    for lease in taken {
        lease.release_unused();
    }
}

#[test]
fn overflow_is_a_named_defect_with_the_lost_sequence_numbers_and_the_queued_frames_stay_intact() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(2));

    for timestamp in [1_000, 2_000, 3_000, 4_000] {
        publish_paired(&rig, timestamp);
    }

    let defects = consumer.drain_defects();
    let lost: Vec<(FrameSequence, i64)> = defects
        .iter()
        .map(|defect| (defect.sequence, defect.sensor_timestamp.as_nanos()))
        .collect();
    assert_eq!(lost, [(FrameSequence(2), 3_000), (FrameSequence(3), 4_000)]);
    assert!(defects.iter().all(|defect| defect.reason == DefectReason::QueueFull));
    assert_eq!(rig.stream.counters().lossless_defects, 2);
    let first = take_queued_frame(&consumer).expect("первый кадр цел");
    let second = take_queued_frame(&consumer).expect("второй кадр цел");
    assert_eq!((timestamp_of(&first), timestamp_of(&second)), (1_000, 2_000));
    assert!(take_queued_frame(&consumer).is_none());
    first.release_unused();
    second.release_unused();
}

#[test]
fn a_defect_carries_the_camera_loss_right_before_the_dropped_frame() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(5));
    // Пять кадров ровно (очередь полна), потом камера не донесла один кадр, и кадр после дыры
    // уже не влез в очередь: дыра перед ним не должна пропасть вместе с ним.
    for timestamp in [1_000, 2_000, 3_000, 4_000, 5_000, 7_000] {
        publish_paired(&rig, timestamp);
    }
    let defects = consumer.drain_defects();
    assert_eq!(defects.len(), 1);
    assert_eq!(defects[0].sensor_timestamp.as_nanos(), 7_000);
    assert_eq!(
        defects[0].camera_loss_before,
        crate::CameraLossBeforeFrame::Lost { frames: 1 }
    );
    while let Some(lease) = take_queued_frame(&consumer) {
        lease.release_unused();
    }
}

#[test]
fn wait_next_wakes_up_on_a_frame_published_by_another_thread() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(2));

    let (poll, waited) = wait_while_another_thread_acts(&consumer, || publish_paired(&rig, 5_000));

    let LosslessPoll::Frame(lease) = poll else {
        panic!("ожидался кадр, пришло {poll:?}");
    };
    assert_eq!(timestamp_of(&lease), 5_000);
    assert!(waited < GENEROUS_WAIT / 2, "разбудил кадр, а не таймаут: {waited:?}");
    lease.release_unused();
}

#[test]
fn wait_next_times_out_on_an_empty_queue_after_the_requested_time() {
    let (_rig, consumer) = rig_with_receiving_consumer(queue_only(2));
    let timeout = Duration::from_millis(60);

    let started = Instant::now();
    let poll = consumer.wait_next(timeout);

    assert!(matches!(poll, LosslessPoll::TimedOut), "пришло {poll:?}");
    assert!(started.elapsed() >= timeout, "ждали меньше запрошенного");
}

#[test]
fn wait_next_wakes_up_on_stream_interruption_from_another_thread() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(2));
    publish_paired(&rig, 1_000);
    let queued = take_queued_frame(&consumer).expect("кадр");
    queued.release_unused();

    let (poll, waited) = wait_while_another_thread_acts(&consumer, || rig.producer.end_stream(rig.epoch));

    let LosslessPoll::Interrupted(interruption) = poll else {
        panic!("ожидалось прерывание, пришло {poll:?}");
    };
    assert_eq!(interruption.cause, StreamInterruptionCause::StreamEnded);
    assert!(
        waited < GENEROUS_WAIT / 2,
        "разбудило прерывание, а не таймаут: {waited:?}"
    );
}

#[test]
fn wait_next_wakes_up_when_receiving_is_stopped_from_another_thread() {
    let (_rig, consumer) = rig_with_receiving_consumer(queue_only(2));

    let (poll, waited) = wait_while_another_thread_acts(&consumer, || {
        consumer.stop_receiving();
    });

    assert!(matches!(poll, LosslessPoll::NotReceiving), "пришло {poll:?}");
    assert!(
        waited < GENEROUS_WAIT / 2,
        "разбудила остановка, а не таймаут: {waited:?}"
    );
}

#[test]
fn begin_stream_over_a_running_stream_reports_the_interruption_before_the_frames_of_the_new_epoch() {
    let (mut rig, consumer) = rig_with_receiving_consumer(queue_only(8));
    for timestamp in [1_000, 2_000, 3_000] {
        publish_paired(&rig, timestamp);
    }
    // Потребитель успел забрать первый кадр и держит его: в очереди остаётся два.
    let held = take_queued_frame(&consumer).expect("первый кадр");

    rig.restart();
    publish_paired(&rig, 9_000);

    let interruption = expect_interruption(&consumer);
    assert_eq!(
        interruption,
        StreamInterruption {
            cause: StreamInterruptionCause::StreamRestarted,
            discarded: Some(DiscardedFrames {
                count: two(),
                first_sequence: FrameSequence(1),
                last_sequence: FrameSequence(2),
            }),
        }
    );
    let after = take_queued_frame(&consumer).expect("кадр новой эпохи идёт после прерывания");
    assert_eq!(timestamp_of(&after), 9_000);
    assert!(
        rig.log.is_returned(2_000) && rig.log.is_returned(3_000),
        "очередь отпущена камере"
    );
    assert!(!rig.log.is_returned(1_000), "кадр в руках потребителя не тронут");
    held.release_unused();
    after.release_unused();
}

#[test]
fn end_stream_reports_the_interruption_and_a_later_stream_continues_after_it() {
    let (mut rig, consumer) = rig_with_receiving_consumer(queue_only(8));
    publish_paired(&rig, 1_000);
    publish_paired(&rig, 2_000);

    rig.producer.end_stream(rig.epoch);

    let interruption = expect_interruption(&consumer);
    assert_eq!(interruption.cause, StreamInterruptionCause::StreamEnded);
    assert_eq!(
        interruption.discarded,
        Some(DiscardedFrames {
            count: two(),
            first_sequence: FrameSequence(0),
            last_sequence: FrameSequence(1),
        })
    );
    assert!(rig.log.is_returned(1_000) && rig.log.is_returned(2_000));
    // Поток начат заново: приём остался включён, и это не новое прерывание (поток не шёл).
    rig.restart();
    publish_paired(&rig, 3_000);
    let lease = take_queued_frame(&consumer).expect("кадр после перезапуска потока");
    assert_eq!(timestamp_of(&lease), 3_000);
    lease.release_unused();
}

#[test]
fn promoting_a_standby_epoch_reports_the_interruption_with_its_own_cause() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(8));
    publish_paired(&rig, 1_000);
    let StandbyBegin::Started(standby) = rig
        .producer
        .begin_standby_stream(Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072))))
    else {
        panic!("тёплая эпоха должна начаться");
    };

    let promotion = rig.producer.promote_standby(standby.epoch);

    assert!(matches!(promotion, StandbyPromotion::Promoted { .. }));
    let interruption = expect_interruption(&consumer);
    assert_eq!(interruption.cause, StreamInterruptionCause::StandbyPromoted);
    assert_eq!(interruption.discarded_count(), 1);
    // Новая показываемая эпоха отдаёт кадры очереди как обычно.
    rig.producer
        .offer_capture_result(standby.epoch, super::support::result_for(2_000), rig.at(1));
    rig.producer.offer_frame(standby.epoch, rig.frame(2_000), rig.at(1));
    let lease = take_queued_frame(&consumer).expect("кадр новой показываемой эпохи");
    assert_eq!(timestamp_of(&lease), 2_000);
    lease.release_unused();
}

#[test]
fn an_interruption_is_not_reported_when_no_stream_was_running_or_receiving_is_off() {
    // Поток ещё не начинали: первый begin_stream ничего не прерывает.
    let stream = RawFrameStream::new(latest_wins_config());
    let consumer = stream.attach_lossless_consumer(queue_only(2));
    consumer.start_receiving();
    let producer = stream.producer();
    let stream_passport = Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072)));
    let first = producer.begin_stream(Arc::clone(&stream_passport));
    assert!(matches!(consumer.wait_next(Duration::ZERO), LosslessPoll::TimedOut));

    // Приём выключен: перезапуск потока события не создаёт, а включение позже начинает с чистого листа.
    consumer.stop_receiving();
    producer.end_stream(first.epoch);
    producer.begin_stream(stream_passport);
    assert!(matches!(consumer.wait_next(Duration::ZERO), LosslessPoll::NotReceiving));
    consumer.start_receiving();
    assert!(matches!(consumer.wait_next(Duration::ZERO), LosslessPoll::TimedOut));
}

#[test]
fn defects_and_interruptions_stay_separate_events() {
    let (mut rig, consumer) = rig_with_receiving_consumer(queue_only(1));
    publish_paired(&rig, 1_000);
    publish_paired(&rig, 2_000);

    rig.restart();

    assert_eq!(consumer.drain_defects().len(), 1, "брак — потерянный кадр 2000");
    let interruption = expect_interruption(&consumer);
    let discarded = interruption.discarded.expect("прерывание — выброшенный кадр 1000");
    assert_eq!(discarded.count.get(), 1);
    assert_eq!(
        (discarded.first_sequence, discarded.last_sequence),
        (FrameSequence(0), FrameSequence(0)),
        "потерянный брак в отпущенные не входит"
    );
}

#[test]
fn the_queue_names_the_frames_it_really_held_even_when_a_neighbour_never_got_its_result() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(8));
    publish_paired(&rig, 1_000);
    // Кадр 1 ждёт ответа камеры, а кадр 2 свой уже получил и опубликован раньше него.
    rig.offer_frame(2_000, 0);
    publish_paired(&rig, 3_000);

    rig.producer.end_stream(rig.epoch);

    let discarded = expect_interruption(&consumer).discarded.expect("в очереди были кадры");
    assert_eq!(discarded.count, two(), "кадр без ответа в очередь не попал");
    assert_eq!(
        (discarded.first_sequence, discarded.last_sequence),
        (FrameSequence(0), FrameSequence(2)),
        "счёт назад от последнего назвал бы кадры 1 и 2, а кадр 0 пропал бы молча"
    );
}

#[test]
fn an_empty_queue_at_the_interruption_names_nothing() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(8));
    publish_paired(&rig, 1_000);
    take_queued_frame(&consumer)
        .expect("кадр забран потребителем")
        .release_unused();

    rig.producer.end_stream(rig.epoch);

    let interruption = expect_interruption(&consumer);
    assert_eq!(interruption.discarded, None);
    assert_eq!(interruption.discarded_count(), 0);
}

#[test]
fn stop_receiving_returns_the_queue_to_the_camera_and_keeps_what_the_consumer_holds() {
    let (rig, consumer) = rig_with_receiving_consumer(queue_only(8));
    for timestamp in [1_000, 2_000, 3_000, 4_000] {
        publish_paired(&rig, timestamp);
    }
    let held = take_queued_frame(&consumer).expect("первый кадр в руках потребителя");

    let stopped = consumer.stop_receiving();

    assert_eq!(stopped.returned_unused, 3);
    assert!(!consumer.is_receiving());
    // 2000 и 3000 были только в очереди и вытеснены видоискателем -> у камеры; 4000 держит ячейка.
    assert!(rig.log.is_returned(2_000) && rig.log.is_returned(3_000));
    assert!(!rig.log.is_returned(1_000) && !rig.log.is_returned(4_000));
    held.release_unused();
    assert!(
        rig.log.is_returned(1_000),
        "лизинг потребителя вернулся ровно после его release"
    );
    publish_paired(&rig, 5_000);
    assert!(matches!(consumer.wait_next(Duration::ZERO), LosslessPoll::NotReceiving));
    assert_eq!(
        rig.stream.counters().lossless_frames_queued,
        4,
        "после остановки очередь кадры не берёт"
    );
    assert_eq!(
        consumer.stop_receiving().returned_unused,
        0,
        "повторная остановка — no-op"
    );
    let ViewfinderPoll::NewFrame(shown) = rig.stream.viewfinder().poll_for_vsync(rig.at(0)) else {
        panic!("кадр видоискателя");
    };
    shown.release_unused();
    assert_eq!(rig.stream.counters().leaked_leases, 0);
    assert!(rig.log.duplicate_returns().is_empty());
}

#[test]
fn start_receiving_twice_keeps_the_queue_and_each_consumer_has_its_own_switch() {
    let mut rig = Rig::new(latest_wins_config());
    let first = rig.stream.attach_lossless_consumer(queue_only(4));
    let second = rig.stream.attach_lossless_consumer(queue_only(4));
    rig.restart();
    first.start_receiving();
    publish_paired(&rig, 1_000);

    first.start_receiving();

    assert!(!second.is_receiving(), "второй потребитель не включён чужим вызовом");
    let lease = take_queued_frame(&first).expect("повторное включение очередь не сбросило");
    assert_eq!(timestamp_of(&lease), 1_000);
    lease.release_unused();
    assert!(matches!(second.wait_next(Duration::ZERO), LosslessPoll::NotReceiving));
}

#[test]
fn dropping_the_consumer_returns_its_queue_and_the_next_stream_pool_forgets_it() {
    let mut rig = Rig::new(latest_wins_config());
    let stayer = rig.stream.attach_lossless_consumer(queue_only(2));
    let leaver = rig.stream.attach_lossless_consumer(LosslessQueuePlan {
        queue_depth: 4.try_into().expect("глубина"),
        held_by_consumer: 1,
    });
    rig.restart();
    stayer.start_receiving();
    leaver.start_receiving();
    assert_eq!(rig.start.pool.lossless, 2 + 4 + 1);
    publish_paired(&rig, 1_000);
    publish_paired(&rig, 2_000);

    drop(leaver);

    assert!(
        !rig.log.is_returned(1_000),
        "доля оставшегося потребителя ещё держит буфер"
    );
    let kept = take_queued_frame(&stayer).expect("очередь оставшегося цела");
    assert_eq!(timestamp_of(&kept), 1_000);
    kept.release_unused();
    assert!(
        rig.log.is_returned(1_000),
        "доля уходящего потребителя была возвращена при отключении, иначе буфер остался бы у камеры в долгу"
    );
    publish_paired(&rig, 3_000);
    assert_eq!(
        rig.stream.counters().lossless_frames_queued,
        2 + 2 + 1,
        "новый кадр взял только оставшийся"
    );
    rig.restart();
    assert_eq!(
        rig.start.pool.lossless, 2,
        "со следующего begin_stream пул без слагаемого ушедшего"
    );
    drop(stayer);
    rig.restart();
    assert_eq!(rig.start.pool.lossless, 0);
    assert_eq!(rig.stream.counters().leaked_leases, 0);
}

#[test]
fn held_by_consumer_adds_to_the_pool_plan_next_to_the_queue_depth() {
    let mut rig = Rig::new(latest_wins_config());
    let baseline = rig.start.pool.reader_max_images();
    let _recorder = rig.stream.attach_lossless_consumer(LosslessQueuePlan {
        queue_depth: 8.try_into().expect("глубина"),
        held_by_consumer: 1,
    });
    assert_eq!(
        rig.start.pool.lossless, 0,
        "подключение вступает со следующего begin_stream"
    );

    rig.restart();

    assert_eq!(rig.start.pool.lossless, 9);
    assert_eq!(rig.start.pool.reader_max_images(), baseline + 9);
}

#[test]
fn queued_frames_are_all_returned_and_nothing_leaks_after_a_whole_recording_cycle() {
    let (mut rig, consumer) = rig_with_receiving_consumer(queue_only(3));
    for timestamp in [1_000, 2_000, 3_000, 4_000, 5_000] {
        publish_paired(&rig, timestamp);
    }
    while let Some(lease) = take_queued_frame(&consumer) {
        lease.release_unused();
    }
    consumer.stop_receiving();
    rig.restart();
    rig.producer.end_stream(rig.epoch);
    drop(consumer);

    let counters = rig.stream.counters();
    assert_eq!(
        (
            counters.leaked_leases,
            counters.frames_leaked,
            counters.frames_outstanding
        ),
        (0, 0, 0)
    );
    assert_eq!(
        counters.frames_offered, counters.frames_returned,
        "каждый буфер вернулся камере"
    );
    assert!(rig.log.duplicate_returns().is_empty());
}
