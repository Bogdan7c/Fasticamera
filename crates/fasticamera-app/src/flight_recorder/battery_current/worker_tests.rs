//! Сетка чтения: шаг ровно в период без накопления дрейфа, опоздавший поток считает пропущенные узлы и не догоняет их.

use std::time::{Duration, Instant};

use super::Schedule;

const PERIOD: Duration = Duration::from_millis(1000);

#[test]
fn an_on_time_read_waits_for_the_rest_of_the_period_and_misses_nothing() {
    let start = Instant::now();
    let mut schedule = Schedule::start(start, PERIOD);

    // Чтение заняло 30 мс: до следующего узла осталось 970 мс.
    let (pause, missed) = schedule.advance(start + Duration::from_millis(30));
    assert_eq!((pause, missed), (Duration::from_millis(970), 0));

    // Второе чтение тоже в срок: сетка не уехала на время первого (нет накопления дрейфа).
    let (pause, missed) = schedule.advance(start + Duration::from_millis(1_050));
    assert_eq!((pause, missed), (Duration::from_millis(950), 0));
}

#[test]
fn a_late_read_counts_the_skipped_nodes_and_reanchors_the_grid() {
    let start = Instant::now();
    let mut schedule = Schedule::start(start, PERIOD);

    // Поток проспал 3,4 с: узлы 1 с, 2 с и 3 с пропущены, следующий — через период от «сейчас».
    let (pause, missed) = schedule.advance(start + Duration::from_millis(3_400));
    assert_eq!(missed, 3, "пропущено три узла");
    assert_eq!(pause, PERIOD, "не догоняем пропущенное, а ждём период");

    // Дальше сетка идёт от новой опоры: следующее чтение в узле 4,4 с, оно закончилось в 4,41 с.
    let (pause, missed) = schedule.advance(start + Duration::from_millis(4_410));
    assert_eq!((pause, missed), (Duration::from_millis(990), 0));
}

#[test]
fn a_read_that_ends_exactly_on_the_next_node_counts_it_as_missed() {
    let start = Instant::now();
    let mut schedule = Schedule::start(start, PERIOD);
    let (_, missed) = schedule.advance(start + PERIOD);
    assert_eq!(missed, 1, "узел уже наступил, пока читали");
}

#[test]
fn a_multi_hour_stall_is_counted_by_arithmetic_not_by_looping() {
    let start = Instant::now();
    let mut schedule = Schedule::start(start, Duration::from_millis(100));
    let (pause, missed) = schedule.advance(start + Duration::from_secs(3 * 3600));
    assert_eq!(missed, 108_000, "три часа по 100 мс");
    assert_eq!(pause, Duration::from_millis(100));
}
