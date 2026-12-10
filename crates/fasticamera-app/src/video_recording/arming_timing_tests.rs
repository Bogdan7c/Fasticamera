//! Сроки ожидания взвода: ожидание снятия выводится из сроков рендера, а не из числа, переписанного руками.

use std::time::Duration;

use render_loop::viewfinder::{VIDEO_STEP_DRAIN_TIMEOUT, VIDEO_STOP_TAIL_STALL, VIDEO_TEARDOWN_WORST_CASE};

use super::arming::{ArmingTiming, RENDER_TEARDOWN_MARGIN};

#[test]
fn the_default_teardown_wait_covers_the_whole_render_teardown_plus_the_margin() {
    let timing = ArmingTiming::default();
    // Хвост стопа и простой шагов идут подряд: ждать меньше их суммы — принять нормальное снятие за сбой.
    assert!(timing.render_teardown >= VIDEO_STOP_TAIL_STALL + VIDEO_STEP_DRAIN_TIMEOUT);
    assert_eq!(
        timing.render_teardown,
        VIDEO_TEARDOWN_WORST_CASE + RENDER_TEARDOWN_MARGIN
    );
    assert!(
        timing.render_teardown > VIDEO_TEARDOWN_WORST_CASE,
        "запас сверх худшего случая нужен: пробуждение потока и опрос статуса не мгновенны"
    );
    assert_eq!(RENDER_TEARDOWN_MARGIN, Duration::from_millis(300));
}
