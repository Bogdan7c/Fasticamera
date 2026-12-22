//! Часы сцены: каждый тест проверяет показания, а не вызовы.

use super::*;

const FIRST: i64 = 7_000_000_000;
const RECHECK: Duration = Duration::from_millis(5);

fn clock() -> Arc<SceneTime> {
    SceneTime::running(FIRST, Duration::from_secs(5), RECHECK)
}

/// Сколько виртуального времени прошло за `real` настоящего.
fn passed_during(time: &SceneTime, real: Duration) -> i64 {
    let before = time.boottime_ns();
    std::thread::sleep(real);
    time.boottime_ns() - before
}

#[test]
fn boottime_starts_the_lead_in_before_the_first_scene_timestamp() {
    let time = clock();
    let now = time.boottime_ns();
    assert!((2_000_000_000..2_100_000_000).contains(&now), "{now}");
}

#[test]
fn a_scene_earlier_than_the_lead_in_does_not_start_before_zero() {
    let time = SceneTime::running(1_000, Duration::from_secs(5), RECHECK);
    assert!(time.boottime_ns() < 100_000_000);
}

#[test]
fn frozen_time_stands_on_every_scale_and_a_speed_change_makes_no_jump() {
    let time = clock();
    time.set_speed(SpeedFactor::new(4.0).expect("скорость"));
    time.freeze();
    let instant = time.instant();
    let monotonic = time.monotonic().expect("MONOTONIC");
    assert_eq!(passed_during(&time, Duration::from_millis(30)), 0);
    assert_eq!(time.instant(), instant);
    assert_eq!(time.monotonic().expect("MONOTONIC"), monotonic);

    // Смена скорости на стоящих часах ничего не двигает, после пуска они идут вчетверо быстрее.
    let stood = time.boottime_ns();
    time.set_speed(SpeedFactor::new(0.25).expect("скорость"));
    assert_eq!(time.boottime_ns(), stood);
    time.unfreeze();
    let slow = passed_during(&time, Duration::from_millis(100));
    assert!((25_000_000..60_000_000).contains(&slow), "{slow}");
    let before_change = time.boottime_ns();
    time.set_speed(SpeedFactor::new(4.0).expect("скорость"));
    assert!(time.boottime_ns() - before_change < 20_000_000, "скачка нет");
    let fast = passed_during(&time, Duration::from_millis(50));
    assert!(fast >= 200_000_000, "{fast}");
}

#[test]
fn a_jump_only_goes_forward() {
    let time = clock();
    time.freeze();
    let start = time.boottime_ns();
    time.advance_to(start + 40);
    assert_eq!(time.boottime_ns(), start + 40);
    time.advance_to(start - 1_000);
    assert_eq!(time.boottime_ns(), start + 40, "назад часы не ходят");
}

#[test]
fn a_still_frame_runs_at_life_pace_until_every_reason_is_gone() {
    let time = clock();
    time.set_speed(SpeedFactor::new(8.0).expect("скорость"));
    time.hold_life_pace(LifePaceReason::Pause);
    time.hold_life_pace(LifePaceReason::EndOfScene);
    time.release_life_pace(LifePaceReason::Pause);
    let held = passed_during(&time, Duration::from_millis(50));
    assert!((50_000_000..200_000_000).contains(&held), "{held}");
    time.release_life_pace(LifePaceReason::EndOfScene);
    let released = passed_during(&time, Duration::from_millis(50));
    assert!(released >= 400_000_000, "{released}");
}

#[test]
fn the_real_wait_follows_the_speed_and_never_exceeds_the_recheck_step() {
    let time = clock();
    let millisecond = Duration::from_millis(1);
    assert_eq!(time.real_wait(millisecond), millisecond);
    assert_eq!(time.real_wait(Duration::MAX), RECHECK);
    time.set_speed(SpeedFactor::new(4.0).expect("скорость"));
    assert_eq!(time.real_wait(millisecond), millisecond / 4);
    time.freeze();
    assert_eq!(
        time.real_wait(Duration::from_nanos(1)),
        RECHECK,
        "на стоящих часах не крутимся"
    );
}

#[test]
fn a_new_clock_stands_at_its_start_until_it_is_let_go() {
    let time = SceneTime::standing(FIRST, Duration::from_secs(5), RECHECK);
    let start = FIRST - 5_000_000_000;
    assert_eq!(time.boottime_ns(), start.max(0));
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(time.boottime_ns(), start.max(0), "стоящие часы ушли");
    time.unfreeze();
    std::thread::sleep(Duration::from_millis(5));
    assert!(time.boottime_ns() > start.max(0), "часы не пошли");
}
