//! Политика `EveryFrame` (видеопуть D1): рендер получает каждый кадр без заполнения запаса и без потерь,
//! пока успевает вычерпывать очередь; переполнение считается и отдаётся рендеру как потери видео.

use super::jitter_buffer::{arrive, tick};
use super::support::{Rig, jitter_buffer_config};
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
fn queue_state_reports_depth_and_overflowed_frames_in_one_read_and_resets_the_counters() {
    let rig = every_frame_rig();
    let viewfinder = rig.stream.viewfinder();
    arrive(&rig, 1_000);
    arrive(&rig, 2_000);
    let before_overflow = viewfinder.take_queue_state();
    assert_eq!(
        (before_overflow.queued_frames, before_overflow.overflowed_frames),
        (2, 0),
        "два кадра в очереди, переполнения нет"
    );
    arrive(&rig, 3_000);
    let after_overflow = viewfinder.take_queue_state();
    assert_eq!(
        after_overflow.queued_frames, 2,
        "ёмкость очереди — 2: старейший вытеснен"
    );
    assert_eq!(after_overflow.overflowed_frames, 1);
    assert_eq!(
        after_overflow.overflow_as_camera_loss, 1,
        "тот же учёт, что у take_overflow_count"
    );
    let drained = viewfinder.take_queue_state();
    assert_eq!(
        (drained.overflowed_frames, drained.overflow_as_camera_loss),
        (0, 0),
        "читается один раз"
    );
    assert_eq!(
        viewfinder.take_overflow_count(),
        0,
        "счётчик потерь камеры уже забран комбинированным чтением"
    );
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
