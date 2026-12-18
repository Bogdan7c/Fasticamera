//! Чтение кадров процессором: желание применяется со следующего потока, пул без рекордера — как раньше (E100).

use std::sync::Arc;

use camera_contract::geometry::PixelSize;
use camera_contract::raw_format::RawFormat;

use super::support::{Rig, latest_wins_config, passport, queue_only};
use crate::cpu_read::{CpuRead, CpuReadWanted};
use crate::stream::{StandbyBegin, StandbyPromotion};

#[test]
fn stream_decides_no_cpu_read_until_a_consumer_wants_it() {
    let rig = Rig::new(latest_wins_config());
    assert_eq!(rig.stream.cpu_read_wanted(), CpuReadWanted::No);
    assert_eq!(rig.start.cpu_read, CpuRead::Disabled);
    assert!(!rig.start.cpu_read.is_enabled());
}

#[test]
fn wish_takes_effect_only_at_the_next_stream_start_and_follows_later_changes() {
    let mut rig = Rig::new(latest_wins_config());
    let pool_before = rig.start.pool;

    rig.stream.set_cpu_read_wanted(CpuReadWanted::Yes);
    assert_eq!(rig.stream.cpu_read_wanted(), CpuReadWanted::Yes);
    // Идущий поток не пересобирается: решение уже ушло камере в ответе на прошлый `begin_stream`.
    assert_eq!(rig.start.cpu_read, CpuRead::Disabled);

    rig.restart();
    assert_eq!(
        rig.start.cpu_read,
        CpuRead::Enabled,
        "следующий поток уже с чтением процессором"
    );
    assert_eq!(rig.start.pool, pool_before, "само чтение процессором пул не меняет");

    rig.stream.set_cpu_read_wanted(CpuReadWanted::No);
    rig.restart();
    assert_eq!(
        rig.start.cpu_read,
        CpuRead::Disabled,
        "выключили — следующий поток снова без него"
    );
}

#[test]
fn standby_stream_gets_its_own_decision_at_its_own_start() {
    let rig = Rig::new(latest_wins_config());
    let standby_passport = Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072)));

    let StandbyBegin::Started(before_wish) = rig.producer.begin_standby_stream(Arc::clone(&standby_passport)) else {
        panic!("тёплая эпоха должна начаться");
    };
    assert_eq!(before_wish.cpu_read, CpuRead::Disabled);

    // Лимит тёплых эпох по умолчанию — одна: прежнюю закрываем, чтобы начать новую.
    rig.producer.end_standby_stream(before_wish.epoch);
    rig.stream.set_cpu_read_wanted(CpuReadWanted::Yes);
    let StandbyBegin::Started(after_wish) = rig.producer.begin_standby_stream(standby_passport) else {
        panic!("вторая тёплая эпоха должна начаться");
    };
    assert_eq!(
        after_wish.cpu_read,
        CpuRead::Enabled,
        "каждый reader решается при своём создании"
    );
    assert_eq!(after_wish.pool, before_wish.pool, "флаг не влияет на размер пула");
}

#[test]
fn stream_without_a_recorder_queue_has_the_same_pool_as_before_any_recorder_existed() {
    let mut rig = Rig::new(latest_wins_config());
    let pool_without_recorder = rig.start.pool;
    assert_eq!(pool_without_recorder.lossless, 0);

    // Рекордер подключился и отключился между потоками: пул растёт ровно на его очередь и возвращается как был.
    let consumer = rig.stream.attach_lossless_consumer(queue_only(8));
    rig.restart();
    assert_eq!(rig.start.pool.lossless, 8);
    assert_eq!(
        rig.start.pool.reader_max_images(),
        pool_without_recorder.reader_max_images() + 8
    );
    drop(consumer);
    rig.restart();
    assert_eq!(
        rig.start.pool, pool_without_recorder,
        "выключенный рекордер даёт пул «как сегодня»"
    );
}

#[test]
fn recorder_can_detach_between_streams_without_losing_or_leaking_a_buffer() {
    let mut rig = Rig::new(latest_wins_config());
    let consumer = rig.stream.attach_lossless_consumer(queue_only(4));
    rig.restart();
    consumer.start_receiving();
    for timestamp in [1_000, 2_000, 3_000] {
        rig.offer_result(timestamp, 0);
        rig.offer_frame(timestamp, 0);
    }
    // Рекордер уходит с кадрами в очереди: все они возвращаются камере, ни один не теряется молча.
    drop(consumer);
    rig.restart();

    let counters = rig.stream.counters();
    assert_eq!(counters.leaked_leases, 0);
    assert_eq!(counters.frames_leaked, 0);
    assert_eq!(counters.frames_outstanding, 0, "на руках ничего не осталось");
    for timestamp in [1_000, 2_000, 3_000] {
        assert!(rig.log.is_returned(timestamp), "буфер {timestamp} возвращён камере");
    }
    assert!(rig.log.duplicate_returns().is_empty());
    assert_eq!(rig.start.pool.lossless, 0);
}

#[test]
fn shown_decision_tells_what_the_running_stream_was_built_with_and_none_without_a_stream() {
    let mut rig = Rig::new(latest_wins_config());
    assert_eq!(rig.stream.shown_cpu_read(), Some(CpuRead::Disabled));

    // Желание поменялось, а поток ещё прежний: владелец видит расхождение — ему нужен перезапуск.
    rig.stream.set_cpu_read_wanted(CpuReadWanted::Yes);
    assert_eq!(rig.stream.shown_cpu_read(), Some(CpuRead::Disabled));

    rig.restart();
    assert_eq!(rig.stream.shown_cpu_read(), Some(CpuRead::Enabled));

    rig.producer.end_stream(rig.start.epoch);
    assert_eq!(rig.stream.shown_cpu_read(), None, "потока нет — решения нет");
    assert!(rig.stream.shown_stream_passport().is_none());
}

#[test]
fn shown_decision_follows_the_stream_that_is_shown_after_a_standby_swap_and_back() {
    let rig = Rig::new(latest_wins_config());
    // Показываемый поток начат БЕЗ чтения процессором, тёплый — С ним.
    rig.stream.set_cpu_read_wanted(CpuReadWanted::Yes);
    let standby_passport = Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072)));
    let StandbyBegin::Started(standby) = rig.producer.begin_standby_stream(standby_passport) else {
        panic!("тёплая эпоха должна начаться");
    };
    assert_eq!(standby.cpu_read, CpuRead::Enabled);
    // Желание потом снято: решение тёплого уже принято и от желания не зависит.
    rig.stream.set_cpu_read_wanted(CpuReadWanted::No);
    assert_eq!(rig.stream.shown_cpu_read(), Some(CpuRead::Disabled));

    let StandbyPromotion::Promoted { demoted_to_standby, .. } = rig.producer.promote_standby(standby.epoch) else {
        panic!("обмен должен состояться");
    };
    assert_eq!(
        rig.stream.shown_cpu_read(),
        Some(CpuRead::Enabled),
        "после обмена показывается reader тёплой эпохи, а не желание"
    );

    // Обратный обмен: прежняя показываемая вернулась из тёплых со своим решением.
    let demoted = demoted_to_standby.expect("прежняя показываемая стала тёплой");
    rig.producer.promote_standby(demoted);
    assert_eq!(rig.stream.shown_cpu_read(), Some(CpuRead::Disabled));
}

#[test]
fn next_frame_sequence_counts_published_frames_across_stream_restarts() {
    let mut rig = Rig::new(latest_wins_config());
    assert_eq!(rig.stream.next_frame_sequence().0, 0, "кадров ещё не было");
    for (index, timestamp) in [1_000, 2_000, 3_000].into_iter().enumerate() {
        rig.offer_result(timestamp, index as u64);
        rig.offer_frame(timestamp, index as u64);
    }
    assert_eq!(
        rig.stream.next_frame_sequence().0,
        3,
        "три кадра опубликованы: следующий — третий"
    );
    rig.restart();
    assert_eq!(
        rig.stream.next_frame_sequence().0,
        3,
        "смена потока номер не обнуляет (по нему рендер сверяет границу сцены)"
    );
}
