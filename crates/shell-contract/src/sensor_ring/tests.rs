//! Тесты кольца отсчётов: читатель получает каждый отсчёт один раз, потеря сообщается явно,
//! читатели независимы, не-число отбрасывается со счётчиком.

use super::*;

/// Тестовый отсчёт: метка и одно число.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TestSample {
    time: BoottimeNanos,
    value: f32,
}

impl RingSample for TestSample {
    fn time(&self) -> BoottimeNanos {
        self.time
    }

    fn is_finite(&self) -> bool {
        self.value.is_finite()
    }
}

fn sample(time_ns: i64) -> TestSample {
    TestSample {
        time: BoottimeNanos::from_nanos(time_ns),
        value: time_ns as f32,
    }
}

fn ring_of(capacity: usize) -> Arc<SampleRing<TestSample>> {
    Arc::new(SampleRing::new(NonZeroUsize::new(capacity).expect("ёмкость")))
}

fn times(samples: &[TestSample]) -> Vec<i64> {
    samples.iter().map(|sample| sample.time.as_nanos()).collect()
}

#[test]
fn reader_gets_every_sample_exactly_once_across_several_reads() {
    let ring = ring_of(10);
    let mut reader = ring.reader_from_oldest();
    for time in 1..=3 {
        ring.push(sample(time));
    }
    let first = reader.read_available();
    assert_eq!(times(&first.samples), vec![1, 2, 3]);
    assert_eq!(first.loss, None);
    // Повторное чтение без новых отсчётов — пусто (ничего не отдаётся дважды).
    assert!(reader.read_available().is_empty());
    for time in 4..=5 {
        ring.push(sample(time));
    }
    let second = reader.read_available();
    assert_eq!(times(&second.samples), vec![4, 5]);
    assert_eq!(second.loss, None);
}

#[test]
fn eviction_that_overtakes_the_cursor_is_reported_with_count_and_time_bounds() {
    let ring = ring_of(3);
    let mut reader = ring.reader_from_oldest();
    for time in [10, 20, 30] {
        ring.push(sample(time));
    }
    assert_eq!(times(&reader.read_available().samples), vec![10, 20, 30]);
    // Читатель ждёт: за это время пришло ещё пять отсчётов, кольцо держит три последних (60, 70, 80),
    // значит пропали 40 и 50.
    for time in [40, 50, 60, 70, 80] {
        ring.push(sample(time));
    }
    let batch = reader.read_available();
    assert_eq!(
        batch.loss,
        Some(SampleLoss {
            lost_samples: 2,
            after: Some(BoottimeNanos::from_nanos(30)),
            before: BoottimeNanos::from_nanos(60),
        })
    );
    assert_eq!(times(&batch.samples), vec![60, 70, 80]);
    // Потеря сообщается один раз: следующее чтение чистое.
    ring.push(sample(90));
    let next = reader.read_available();
    assert_eq!(next.loss, None);
    assert_eq!(times(&next.samples), vec![90]);
}

#[test]
fn a_reader_that_never_read_reports_loss_without_an_after_time() {
    let ring = ring_of(2);
    let mut reader = ring.reader_from_now();
    for time in 1..=5 {
        ring.push(sample(time));
    }
    let batch = reader.read_available();
    let loss = batch.loss.expect("кольцо обогнало читателя");
    assert_eq!(loss.lost_samples, 3);
    assert_eq!(loss.after, None);
    assert_eq!(loss.before, BoottimeNanos::from_nanos(4));
    assert_eq!(times(&batch.samples), vec![4, 5]);
}

#[test]
fn readers_are_independent_of_each_other() {
    let ring = ring_of(4);
    let mut fast = ring.reader_from_oldest();
    let mut slow = ring.reader_from_oldest();
    for time in 1..=3 {
        ring.push(sample(time));
    }
    assert_eq!(times(&fast.read_available().samples), vec![1, 2, 3]);
    // Чтение быстрого не сдвинуло медленного.
    ring.push(sample(4));
    assert_eq!(times(&slow.read_available().samples), vec![1, 2, 3, 4]);
    assert_eq!(times(&fast.read_available().samples), vec![4]);
}

#[test]
fn new_readers_start_where_they_say_and_get_no_loss_for_what_was_evicted_before_them() {
    let ring = ring_of(3);
    for time in 1..=6 {
        ring.push(sample(time));
    }
    // В кольце 4, 5, 6; единица-тройка вытеснены до появления читателей.
    let mut from_oldest = ring.reader_from_oldest();
    let first = from_oldest.read_available();
    assert_eq!(times(&first.samples), vec![4, 5, 6]);
    assert_eq!(first.loss, None);
    let mut from_now = ring.reader_from_now();
    assert!(from_now.read_available().is_empty());
    let mut from_time = ring.reader_from_time(BoottimeNanos::from_nanos(5));
    assert_eq!(times(&from_time.read_available().samples), vec![5, 6]);
    // Время старше всего лежащего: читатель начинает с самого старого, без потери.
    let mut from_the_past = ring.reader_from_time(BoottimeNanos::from_nanos(0));
    let batch = from_the_past.read_available();
    assert_eq!(batch.loss, None);
    assert_eq!(times(&batch.samples), vec![4, 5, 6]);
    // Время позже всего лежащего: только будущие отсчёты.
    let mut from_the_future = ring.reader_from_time(BoottimeNanos::from_nanos(100));
    assert!(from_the_future.read_available().is_empty());
    ring.push(sample(7));
    assert_eq!(times(&from_the_future.read_available().samples), vec![7]);
}

#[test]
fn rejected_samples_take_no_sequence_number_and_are_not_a_loss_for_readers() {
    let ring = ring_of(5);
    let mut reader = ring.reader_from_oldest();
    ring.push(sample(10));
    // Непорядок и не-число в кольцо не попали.
    assert_eq!(ring.push(sample(10)), RingPushOutcome::RejectedOutOfOrder);
    assert_eq!(ring.push(sample(5)), RingPushOutcome::RejectedOutOfOrder);
    let broken = TestSample {
        time: BoottimeNanos::from_nanos(20),
        value: f32::NAN,
    };
    assert_eq!(ring.push(broken), RingPushOutcome::RejectedNonFinite);
    ring.push(sample(30));
    let batch = reader.read_available();
    assert_eq!(times(&batch.samples), vec![10, 30]);
    assert_eq!(batch.loss, None);
    assert_eq!(
        ring.stats(),
        RingStats {
            stored: 2,
            evicted: 0,
            rejected_out_of_order: 2,
            rejected_non_finite: 1,
        }
    );
}

#[test]
fn infinite_values_are_rejected_like_nan() {
    let ring = ring_of(3);
    let infinite = TestSample {
        time: BoottimeNanos::from_nanos(1),
        value: f32::INFINITY,
    };
    assert_eq!(ring.push(infinite), RingPushOutcome::RejectedNonFinite);
    assert!(ring.is_empty());
    assert_eq!(ring.stats().rejected_non_finite, 1);
}

#[test]
fn peek_does_not_move_the_cursor_until_the_batch_is_acknowledged() {
    let ring = ring_of(10);
    let mut reader = ring.reader_from_oldest();
    ring.push(sample(1));
    ring.push(sample(2));
    let peeked = reader.peek_available();
    // Запись на диск не удалась — курсор не двигали, отсчёты придут снова вместе с новыми.
    ring.push(sample(3));
    let again = reader.peek_available();
    assert_eq!(times(&again.samples), vec![1, 2, 3]);
    reader.acknowledge(&again);
    assert!(reader.peek_available().is_empty());
    // Устаревшая пачка курсор назад не возвращает.
    reader.acknowledge(&peeked);
    assert!(reader.peek_available().is_empty());
    ring.push(sample(4));
    assert_eq!(times(&reader.read_available().samples), vec![4]);
}

#[test]
fn loss_is_reported_again_by_peek_until_acknowledged() {
    let ring = ring_of(2);
    let mut reader = ring.reader_from_oldest();
    ring.push(sample(1));
    assert_eq!(times(&reader.read_available().samples), vec![1]);
    for time in 2..=5 {
        ring.push(sample(time));
    }
    let first_peek = reader.peek_available();
    assert_eq!(first_peek.loss.map(|loss| loss.lost_samples), Some(2));
    assert_eq!(reader.peek_available().loss, first_peek.loss);
    reader.acknowledge(&first_peek);
    assert_eq!(reader.peek_available().loss, None);
}

#[test]
fn interval_query_and_latest_work_as_before_on_the_generic_ring() {
    let ring = ring_of(10);
    for time in [10, 20, 30, 40] {
        ring.push(sample(time));
    }
    let window = ring.samples_between(BoottimeNanos::from_nanos(20), BoottimeNanos::from_nanos(30));
    assert_eq!(times(&window), vec![20, 30]);
    assert_eq!(ring.latest().map(|sample| sample.time.as_nanos()), Some(40));
    assert_eq!(ring.len(), 4);
    // Выборка по интервалу не двигает читателей.
    let mut reader = ring.reader_from_oldest();
    assert_eq!(times(&reader.read_available().samples), vec![10, 20, 30, 40]);
}

#[test]
fn reading_from_an_empty_ring_is_an_empty_batch() {
    let ring = ring_of(3);
    let mut reader = ring.reader_from_oldest();
    let batch = reader.read_available();
    assert!(batch.is_empty());
    assert_eq!(batch.loss, None);
}

#[test]
fn capacity_is_taken_from_the_constructor() {
    assert_eq!(ring_of(7).capacity().get(), 7);
}

#[test]
fn eviction_counter_matches_the_number_lost_to_a_reader_that_never_read() {
    let ring = ring_of(4);
    let mut reader = ring.reader_from_oldest();
    for time in 1..=10 {
        ring.push(sample(time));
    }
    let batch = reader.read_available();
    assert_eq!(batch.loss.map(|loss| loss.lost_samples), Some(ring.stats().evicted));
    assert_eq!(batch.samples.len() as u64 + ring.stats().evicted, ring.stats().stored);
}

#[test]
fn window_read_returns_the_same_samples_as_the_interval_query_and_intact_start_while_nothing_is_evicted() {
    let ring = ring_of(10);
    for time in [10, 20, 30, 40] {
        ring.push(sample(time));
    }
    let from = BoottimeNanos::from_nanos(20);
    let to = BoottimeNanos::from_nanos(35);
    let window = ring.read_window(from, to);
    assert_eq!(times(&window.samples), vec![20, 30]);
    assert_eq!(window.samples, ring.samples_between(from, to));
    assert_eq!(window.start, WindowStart::Intact);
}

#[test]
fn window_whose_start_was_evicted_is_marked_and_keeps_only_what_is_left() {
    let ring = ring_of(3);
    for time in [10, 20, 30, 40, 50] {
        ring.push(sample(time));
    }
    // В кольце 30, 40, 50; вытеснены 10 и 20.
    let window = ring.read_window(BoottimeNanos::from_nanos(15), BoottimeNanos::from_nanos(45));
    assert_eq!(
        times(&window.samples),
        vec![30, 40],
        "урезанное окно отдаёт то, что осталось"
    );
    assert_eq!(
        window.start,
        WindowStart::Evicted,
        "окно начиналось на 15 нс: вытесненный 20 в него входил"
    );
}

#[test]
fn eviction_older_than_the_window_start_does_not_truncate_it() {
    let ring = ring_of(3);
    for time in [10, 20, 30, 40, 50] {
        ring.push(sample(time));
    }
    // Вытеснены 10 и 20, но окно начинается позже последнего вытесненного: ему ничего не потеряно.
    let window = ring.read_window(BoottimeNanos::from_nanos(21), BoottimeNanos::from_nanos(45));
    assert_eq!(times(&window.samples), vec![30, 40]);
    assert_eq!(window.start, WindowStart::Intact);
    // Граница включительна: окно ровно с метки вытесненного отсчёта его потеряло.
    let edge = ring.read_window(BoottimeNanos::from_nanos(20), BoottimeNanos::from_nanos(45));
    assert_eq!(edge.start, WindowStart::Evicted);
}

#[test]
fn rejected_samples_are_not_evictions_and_an_inverted_window_is_never_truncated() {
    let ring = ring_of(3);
    ring.push(sample(10));
    ring.push(sample(5)); // не по порядку: отвергнут, ничего не вытеснено
    ring.push(TestSample {
        time: BoottimeNanos::from_nanos(20),
        value: f32::NAN,
    });
    let intact = ring.read_window(BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(100));
    assert_eq!(times(&intact.samples), vec![10]);
    assert_eq!(intact.start, WindowStart::Intact);

    for time in [20, 30, 40, 50] {
        ring.push(sample(time));
    }
    let inverted = ring.read_window(BoottimeNanos::from_nanos(50), BoottimeNanos::from_nanos(0));
    assert!(inverted.samples.is_empty());
    assert_eq!(inverted.start, WindowStart::Intact);
}

#[test]
fn window_read_does_not_change_the_ring_or_its_readers() {
    let ring = ring_of(3);
    let mut reader = ring.reader_from_oldest();
    for time in [10, 20, 30, 40] {
        ring.push(sample(time));
    }
    let stats_before = ring.stats();
    let _ = ring.read_window(BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(100));
    assert_eq!(ring.stats(), stats_before);
    let batch = reader.read_available();
    assert_eq!(times(&batch.samples), vec![20, 30, 40]);
    assert_eq!(batch.loss.map(|loss| loss.lost_samples), Some(1));
}
