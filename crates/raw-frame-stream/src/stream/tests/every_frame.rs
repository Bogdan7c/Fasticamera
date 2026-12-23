//! Политика `EveryFrame` (видеопуть D1): рендер получает каждый кадр без заполнения запаса и без потерь,
//! пока успевает вычерпывать очередь; переполнение считается и отдаётся рендеру как потери видео.

use std::sync::Arc;
use std::time::Instant;

use super::jitter_buffer::{arrive, tick};
use super::support::{Rig, jitter_buffer_config};
use crate::config::VideoQueueDemand;
use crate::pool::VideoPoolDemand;
use crate::stream::{FrameArrivalListener, OverflowedFrame, ViewfinderPeek};
use crate::viewfinder_pacing::{ViewfinderPacing, ViewfinderPacingSwitch};

fn every_frame_rig() -> Rig {
    let rig = Rig::new(jitter_buffer_config());
    assert_eq!(
        rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame),
        ViewfinderPacingSwitch::Switched
    );
    rig
}

#[test]
fn every_frame_hands_out_the_first_frame_without_priming() {
    let rig = every_frame_rig();
    arrive(&rig, 1_000);
    assert_eq!(tick(&rig), Some(1_000), "без заполнения запаса: кадр сразу");
    assert_eq!(rig.stream.counters().viewfinder_polls_while_priming, 0);
}

#[test]
fn every_frame_drains_all_queued_frames_in_order_on_one_wake() {
    let rig = every_frame_rig();
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    // Два прихода между пробуждениями: оба кадра выдаются подряд, старейший первым.
    assert_eq!(tick(&rig), Some(1_000));
    assert_eq!(tick(&rig), Some(2_000));
    assert_eq!(tick(&rig), None);
    let counters = rig.stream.counters();
    assert_eq!(counters.viewfinder_delivered, 2);
    assert_eq!(counters.dropped_jitter_overflow, 0);
    assert_eq!(rig.stream.viewfinder().take_overflow_count(), 0);
}

#[test]
fn every_frame_overflow_is_counted_once_for_the_renderer() {
    let rig = every_frame_rig();
    // `max_queued` = 2: третий приход без опроса отпускает старейший.
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    arrive(&rig, 3_000);
    assert!(rig.log.is_returned(1_000));
    let viewfinder = rig.stream.viewfinder();
    assert_eq!(viewfinder.take_overflow_count(), 1);
    assert_eq!(viewfinder.take_overflow_count(), 0, "счётчик читается один раз");
    assert_eq!(rig.stream.counters().dropped_jitter_overflow, 1);
    assert_eq!(tick(&rig), Some(2_000));
    assert_eq!(tick(&rig), Some(3_000));
}

#[test]
fn queue_state_reports_depth_and_each_overflowed_frame_in_one_read_and_resets() {
    let rig = every_frame_rig();
    let viewfinder = rig.stream.viewfinder();
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    let before_overflow = viewfinder.take_queue_state();
    assert_eq!(
        (before_overflow.queued_frames, before_overflow.overflowed.len()),
        (2, 0),
        "два кадра в очереди, переполнения нет"
    );
    arrive(&rig, 3_000);
    let after_overflow = viewfinder.take_queue_state();
    assert_eq!(
        after_overflow.queued_frames, 2,
        "ёмкость очереди — 2: старейший вытеснен"
    );
    assert_eq!(
        after_overflow.overflowed,
        vec![OverflowedFrame {
            sequence: 0,
            sensor_timestamp_ns: 1_000,
            camera_lost_before: 0
        }],
        "вытеснен кадр с меткой 1000, потерь камеры перед ним нет"
    );
    let drained = viewfinder.take_queue_state();
    assert!(drained.overflowed.is_empty(), "читается один раз");
    assert_eq!(
        viewfinder.take_overflow_count(),
        0,
        "записи о вытеснении уже забраны комбинированным чтением"
    );
}

#[test]
fn a_deeper_video_queue_absorbs_a_longer_stall_and_still_overflows_beyond_its_depth() {
    let rig = every_frame_rig();
    let viewfinder = rig.stream.viewfinder();
    // Глубина видеопути задаётся при начале потока по заказанной глубокой очереди (6 кадров).
    let mut deep_rig = {
        let mut config = jitter_buffer_config();
        config.video_queue_depth_frames = 6;
        Rig::new(config)
    };
    deep_rig
        .stream
        .set_video_pool_demand(VideoPoolDemand {
            queue: VideoQueueDemand::VideoDepth,
            ..VideoPoolDemand::default()
        })
        .expect("в пределах");
    deep_rig.restart();
    assert_eq!(
        deep_rig.start.pool.video_queue, 4,
        "6 кадров очереди минус 2 кадра фото-буфера: пул растёт на 4 буфера"
    );
    deep_rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame);
    // Поток рендера «стоит»: шесть приходов подряд помещаются без потерь, седьмой вытесняет старейший.
    for index in 0..6 {
        arrive(&deep_rig, 1_000 + index);
    }
    assert!(deep_rig.stream.viewfinder().take_queue_state().overflowed.is_empty());
    arrive(&deep_rig, 1_006);
    let state = deep_rig.stream.viewfinder().take_queue_state();
    assert_eq!(
        (state.queued_frames, state.overflowed.len()),
        (6, 1),
        "очередь видеопути вмещает 6 кадров"
    );
    // Фото-очередь (`rig`) осталась прежней глубины: два кадра.
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    arrive(&rig, 3_000);
    assert_eq!(viewfinder.take_queue_state().overflowed.len(), 1);
}

/// Слушатель прихода получает уведомление на каждый принятый кадр, молчит на выдаче кадра рендеру и после отписки.
#[test]
fn the_arrival_listener_hears_arrivals_only_and_stops_after_unsubscribe() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counting(Arc<AtomicUsize>);
    impl FrameArrivalListener for Counting {
        fn frame_arrived(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let rig = every_frame_rig();
    let heard = Arc::new(AtomicUsize::new(0));
    rig.stream
        .viewfinder()
        .set_arrival_listener(Some(Arc::new(Counting(Arc::clone(&heard)))));
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    assert_eq!(heard.load(Ordering::SeqCst), 2, "два принятых кадра - два уведомления");
    // Опрос очереди рендером кадра не приносит: слушатель молчит.
    assert_eq!(tick(&rig), Some(1_000));
    assert_eq!(heard.load(Ordering::SeqCst), 2, "выдача кадра рендеру - не приход");
    rig.stream.viewfinder().set_arrival_listener(None);
    arrive(&rig, 3_000);
    assert_eq!(heard.load(Ordering::SeqCst), 2, "после отписки уведомлений нет");
}

#[test]
fn switching_back_restores_the_jitter_buffer_without_losing_frames() {
    let rig = every_frame_rig();
    arrive(&rig, 1_000);
    let viewfinder = rig.stream.viewfinder();
    assert_eq!(
        viewfinder.set_pacing(ViewfinderPacing::JitterBuffer),
        ViewfinderPacingSwitch::Switched
    );
    assert_eq!(viewfinder.pacing(), ViewfinderPacing::JitterBuffer);
    arrive(&rig, 2_000);
    // Буфер с запасом снова заполняется, но кадр 1000 не потерян.
    assert_eq!(tick(&rig), Some(1_000));
    assert_eq!(rig.stream.counters().dropped_jitter_overflow, 0);
}

/// Кадр, выброшенный переполнением, мог нести запись «перед ним камера потеряла N кадров». Рендер читает потери
/// только у обработанных кадров, поэтому эти N обязаны уйти в счётчик переполнения вместе с самим кадром:
/// иначе дыра в файле остаётся без объяснения.
#[test]
fn an_overflowed_frame_hands_over_the_camera_loss_it_carried_to_the_renderer_counter() {
    const STEP: i64 = 33_333_333;
    const FIRST: i64 = 1_000_000_000;
    let rig = every_frame_rig();
    // Пять кадров ровным шагом, каждый сразу вычерпан: опора темпа набрана, потерь нет.
    for index in 0..5 {
        arrive(&rig, FIRST + index * STEP);
        assert_eq!(tick(&rig), Some(FIRST + index * STEP));
    }
    assert_eq!(rig.stream.viewfinder().take_overflow_count(), 0);

    // Камера потеряла три кадра (дыра в 4 шага), и без вычерпывания пришли ещё два: `max_queued` = 2, поэтому
    // кадр с дырой (старейший) выброшен вместе с записью о трёх потерянных перед ним.
    arrive(&rig, FIRST + 8 * STEP);
    arrive(&rig, FIRST + 9 * STEP);
    arrive(&rig, FIRST + 10 * STEP);
    assert_eq!(
        rig.stream.viewfinder().take_overflow_count(),
        1 + 3,
        "сам выброшенный кадр + три кадра, потерянных камерой перед ним"
    );
    assert_eq!(
        rig.stream.camera_losses().lost_frames,
        3,
        "камерная потеря посчитана потоком"
    );
}

#[test]
fn the_next_queued_timestamp_names_the_oldest_waiting_frame_without_taking_it() {
    let rig = every_frame_rig();
    assert_eq!(
        rig.stream.viewfinder().next_queued_sensor_timestamp_ns(),
        None,
        "очередь пуста"
    );
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    let viewfinder = rig.stream.viewfinder();
    assert_eq!(viewfinder.next_queued_sensor_timestamp_ns(), Some(1_000));
    assert_eq!(
        viewfinder.next_queued_sensor_timestamp_ns(),
        Some(1_000),
        "вопрос ничего не забирает"
    );
    assert_eq!(
        rig.stream.counters().viewfinder_delivered,
        0,
        "кадры не выданы и не посчитаны выданными"
    );
    assert_eq!(tick(&rig), Some(1_000), "кадр на месте и выдаётся первым");
    assert_eq!(
        viewfinder.next_queued_sensor_timestamp_ns(),
        Some(2_000),
        "теперь следующий — второй"
    );
    assert_eq!(tick(&rig), Some(2_000));
    assert_eq!(viewfinder.next_queued_sensor_timestamp_ns(), None);
}

#[test]
fn peeking_names_the_frame_the_next_poll_will_give_and_changes_nothing() {
    let rig = every_frame_rig();
    let viewfinder = rig.stream.viewfinder();
    assert_eq!(
        viewfinder.peek_for_vsync(Instant::now()),
        ViewfinderPeek::NoNewFrame,
        "поток идёт, кадров ещё нет"
    );
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    for attempt in 0..2 {
        let ViewfinderPeek::NextFrame(passport) = viewfinder.peek_for_vsync(Instant::now()) else {
            panic!("в очереди есть кадр (попытка {attempt})");
        };
        assert_eq!(passport.sensor_timestamp.as_nanos(), 1_000, "самый старый из ждущих");
    }
    assert_eq!(
        rig.stream.counters().viewfinder_delivered,
        0,
        "просмотр не считается выдачей"
    );
    assert_eq!(tick(&rig), Some(1_000), "именно этот кадр и выдан следующим");
    assert_eq!(tick(&rig), Some(2_000), "второй кадр на месте");
}

#[test]
fn peeking_tells_an_empty_queue_from_a_stream_that_is_gone() {
    let rig = every_frame_rig();
    let viewfinder = rig.stream.viewfinder();
    arrive(&rig, 1_000);
    assert_eq!(tick(&rig), Some(1_000));
    assert_eq!(viewfinder.peek_for_vsync(Instant::now()), ViewfinderPeek::NoNewFrame);
    rig.stream.producer().end_stream(rig.epoch);
    assert_eq!(
        viewfinder.peek_for_vsync(Instant::now()),
        ViewfinderPeek::StreamInactive,
        "поток ушёл: это не «кадра пока нет»"
    );
}
