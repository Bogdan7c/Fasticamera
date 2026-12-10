//! Асинхронное снятие взвода (пакет C, C3): `Disarm` у рендера принимается сразу, фаза `Disarmed` наступает позже.
//! Камера и пул возвращаются к базе ТОЛЬКО после неё; исход ожидания типизирован и виден в результате.

use std::time::{Duration, Instant};

use fasticamera::video_recording::{ArmingTiming, CameraSetup, DisarmOutcome};
use render_loop::viewfinder::VideoProbeCommandKind;
use video_contract::StabilizationMode;
use video_stabilization::{StabilizationLatencyBudgets, VideoOrientationHint};

use super::arm_rig::{ArmRig, video_arm_request};
use super::fakes::DisarmCompletion;

fn armed_rig(timing: ArmingTiming) -> ArmRig {
    let mut rig = ArmRig::start_with(StabilizationLatencyBudgets::DEFAULT, timing);
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            VideoOrientationHint::Portrait90,
        ))
        .expect("взвод");
    rig
}

fn timing_with_teardown(limit: Duration) -> ArmingTiming {
    ArmingTiming {
        render_teardown: limit,
        ..ArmingTiming::default()
    }
}

#[test]
fn the_camera_and_pool_return_only_after_the_render_finishes_the_teardown() {
    let mut rig = armed_rig(timing_with_teardown(Duration::from_secs(3)));
    let teardown_delay = Duration::from_millis(250);
    rig.render.complete_disarm(DisarmCompletion::After(teardown_delay));
    let configures_armed = rig.configures();

    let started = Instant::now();
    let outcome = rig.recorder.disarm_preview().expect("снятие");

    assert_eq!(outcome, DisarmOutcome::Disarmed);
    assert!(
        rig.pool.last_set_at().duration_since(started) >= teardown_delay,
        "возврат пула к базе начался раньше, чем рендер доделал снятие: лизинги кадров ещё могли быть у рендера"
    );
    assert_eq!(rig.pool.pending(), rig.plan.photo_baseline());
    assert_eq!(
        rig.configures(),
        configures_armed + 1,
        "камера вернулась к базовому потоку"
    );
    assert_eq!(rig.render.video_command_count(VideoProbeCommandKind::Disarm), 1);
}

#[test]
fn a_teardown_that_never_finishes_ends_in_a_loud_typed_timeout_and_the_camera_is_still_restored() {
    let mut rig = armed_rig(timing_with_teardown(Duration::from_millis(300)));
    rig.render.complete_disarm(DisarmCompletion::Never);
    let configures_armed = rig.configures();

    let started = Instant::now();
    let outcome = rig.recorder.disarm_preview().expect("снятие");
    let waited = started.elapsed();

    assert_eq!(
        outcome,
        DisarmOutcome::RenderTeardownUnconfirmed {
            render: fasticamera::video_recording::render_confirm::RenderTeardownWait::TimedOut,
            restore_failures: Vec::new(),
        }
    );
    assert!(waited >= Duration::from_millis(300), "ждали весь срок: {waited:?}");
    assert!(
        waited < Duration::from_secs(2),
        "срок ограничен, а не бесконечен: {waited:?}"
    );
    assert_eq!(
        rig.pool.pending(),
        rig.plan.photo_baseline(),
        "камеру вечно не держим: база возвращена"
    );
    assert_eq!(rig.configures(), configures_armed + 1);
    assert!(!rig.recorder.is_preview_armed());
}

#[test]
fn without_render_diagnostics_the_disarm_does_not_wait_at_all() {
    let mut rig = armed_rig(timing_with_teardown(Duration::from_secs(5)));
    // Статус рендера есть, диагностики видоискателя (а с ней и фазы пути) нет; завершения снятия никто не обещает.
    rig.render.status.lock().unwrap().backend.viewfinder = None;
    rig.render.complete_disarm(DisarmCompletion::Never);

    let started = Instant::now();
    let outcome = rig.recorder.disarm_preview().expect("снятие");

    assert_eq!(outcome, DisarmOutcome::Disarmed, "подтвердить нечем — не ошибка");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "ждать нечего: {:?}",
        started.elapsed()
    );
}

#[test]
fn an_undeliverable_disarm_is_reported_instead_of_waiting_for_a_phase_that_will_never_come() {
    let mut rig = armed_rig(timing_with_teardown(Duration::from_secs(5)));
    rig.render.make_undeliverable(Some(VideoProbeCommandKind::Disarm));
    let configures_armed = rig.configures();

    let started = Instant::now();
    let outcome = rig.recorder.disarm_preview().expect("снятие");

    assert_eq!(
        outcome,
        DisarmOutcome::RenderTeardownUnconfirmed {
            render: fasticamera::video_recording::render_confirm::RenderTeardownWait::CommandNotDelivered,
            restore_failures: Vec::new(),
        }
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "недоставленную команду не ждём"
    );
    assert_eq!(
        rig.configures(),
        configures_armed + 1,
        "камера всё равно возвращена к базе"
    );
}
