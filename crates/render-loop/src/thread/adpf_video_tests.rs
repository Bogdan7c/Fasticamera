//! Тесты подсказки системе по шагам видео (пакет P7) на подделке службы: единица работы, цель, период камеры,
//! жизненный цикл сессии, отказы и развязка с отчётами экрана.

use std::sync::Arc;
use std::time::Duration;

use shell_contract::clock::MonotonicNanos;
use shell_contract::performance_hint::HintThreadId;
use shell_contract::performance_hint::PerformanceHintError;
use shell_contract::performance_hint::fake::{FakeHintBehavior, FakePerformanceHints};

use super::super::{AdpfReporter, PresentedFrameWork};
use super::*;
use crate::backend::FrameGpuTiming;
use crate::config::{AdpfConfig, AdpfMode, VideoStepTargetFraction};

const RENDER_TID: i32 = 4242;
const PERIOD_60: Duration = Duration::from_nanos(16_666_667);
const PERIOD_30: Duration = Duration::from_nanos(33_333_333);
const SCREEN_PERIOD_120: Duration = Duration::from_nanos(8_333_333);

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn hint(fraction: f64) -> VideoPerformanceHint {
    VideoPerformanceHint::VideoStep {
        target_fraction: VideoStepTargetFraction::new(fraction).expect("доля в диапазоне"),
    }
}

fn reporter(video: VideoPerformanceHint, screen: AdpfMode, fake: &FakePerformanceHints) -> AdpfReporter {
    AdpfReporter::new(
        AdpfConfig {
            mode: screen,
            target_fraction: 0.75,
            gpu_report_wait_frames: 3,
        },
        Arc::new(fake.clone()),
    )
    .with_video_step_hint(video)
}

/// Шаг номер `index` на камере с периодом `period`: CPU 2 мс, GPU `gpu`.
fn step(index: u64, period: Duration, gpu: Duration) -> VideoStepWork {
    VideoStepWork {
        started_at: MonotonicNanos::from_nanos(1_000_000_000 + i64::try_from(index).expect("индекс") * 16_666_667),
        cpu: ms(2),
        gpu,
        camera_frame_period: period,
    }
}

fn steps(count: u64, period: Duration, gpu: Duration) -> Vec<VideoStepWork> {
    (0..count).map(|index| step(index, period, gpu)).collect()
}

fn screen_frame(index: u64) -> PresentedFrameWork {
    PresentedFrameWork {
        frame_index: index,
        period_start: MonotonicNanos::from_nanos(2_000_000_000 + i64::try_from(index).expect("индекс") * 8_333_333),
        cpu: ms(1),
    }
}

#[test]
fn n_steps_give_n_reports_with_gpu_plus_cpu_and_the_target_is_the_camera_period_times_the_fraction() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    let works = steps(7, PERIOD_60, ms(12));
    adpf.video_steps_finished(&works);

    let journal = fake.journal();
    assert_eq!(journal.sessions_created, vec![vec![HintThreadId::from_raw(RENDER_TID)]]);
    assert_eq!(
        journal.initial_targets,
        vec![PERIOD_60.mul_f64(0.63)],
        "цель = период камеры × доля"
    );
    assert_eq!(journal.reports.len(), 7, "по отчёту на шаг");
    for (report, work) in journal.reports.iter().zip(&works) {
        assert_eq!(report.period_start(), work.started_at);
        assert_eq!(report.cpu(), ms(2));
        assert_eq!(report.gpu(), Some(ms(12)));
        assert_eq!(report.total(), ms(14), "общая = GPU шага + CPU шага");
    }
    let status = adpf.video_step_status();
    assert_eq!(status.session, AdpfSessionState::Active);
    assert_eq!(status.reports_sent, 7);
    assert_eq!(status.sessions_created, 1);
    assert_eq!(status.target, Some(PERIOD_60.mul_f64(0.63)));
    assert_eq!(status.last_actual, Some(ms(14)));
    assert_eq!(status.mode, hint(0.63));
}

#[test]
fn the_fraction_boundaries_give_exact_targets() {
    for fraction in [0.3, 1.0] {
        let fake = FakePerformanceHints::new(RENDER_TID);
        let mut adpf = reporter(hint(fraction), AdpfMode::Disabled, &fake);
        adpf.video_workload_changed(VideoWorkload::Armed);
        adpf.video_steps_finished(&steps(1, PERIOD_60, ms(10)));
        assert_eq!(
            fake.journal().initial_targets,
            vec![PERIOD_60.mul_f64(fraction)],
            "{fraction}"
        );
    }
}

#[test]
fn with_the_switch_off_nothing_reaches_the_platform_even_while_armed() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(VideoPerformanceHint::Off, AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(20, PERIOD_60, ms(12)));
    adpf.video_workload_changed(VideoWorkload::Idle);

    let journal = fake.journal();
    assert_eq!(journal.create_attempts, 0, "ни одной попытки создать сессию");
    assert!(journal.reports.is_empty());
    assert!(journal.target_updates.is_empty());
    let status = adpf.video_step_status();
    assert_eq!(status.session, AdpfSessionState::Disabled);
    assert_eq!((status.reports_sent, status.sessions_created), (0, 0));
    assert_eq!(status.mode, VideoPerformanceHint::Off);
}

#[test]
fn steps_are_ignored_until_the_video_path_is_armed() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    assert_eq!(
        adpf.video_step_status().session,
        AdpfSessionState::Pending,
        "включено, ждёт"
    );
    adpf.video_steps_finished(&steps(5, PERIOD_60, ms(12)));
    assert_eq!(
        fake.journal().create_attempts,
        0,
        "взвода нет: работы отброшены без вызовов"
    );
    assert_eq!(adpf.video_step_status().reports_sent, 0);
}

#[test]
fn an_unsupported_device_is_a_distinct_state_and_is_not_retried_on_every_step() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    fake.set_behavior(FakeHintBehavior {
        create_error: Some(PerformanceHintError::Unsupported {
            reason: "тест: ADPF нет".to_owned(),
        }),
        ..FakeHintBehavior::default()
    });
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    for batch in 0..10 {
        adpf.video_steps_finished(&steps(3, PERIOD_60, ms(12)));
        assert_eq!(fake.journal().create_attempts, 1, "после пачки {batch}: повторов нет");
    }
    let status = adpf.video_step_status();
    assert_eq!(status.session, AdpfSessionState::Unsupported);
    assert_eq!(
        (
            status.session_create_failures,
            status.reports_sent,
            status.sessions_created
        ),
        (1, 0, 0)
    );

    // Новый взвод видеопути — новая попытка (а не новый шаг).
    adpf.video_workload_changed(VideoWorkload::Idle);
    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(3, PERIOD_60, ms(12)));
    assert_eq!(fake.journal().create_attempts, 2);
    assert_eq!(adpf.video_step_status().session_create_failures, 2);
}

#[test]
fn a_failed_creation_is_told_apart_from_an_unsupported_platform() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    fake.set_behavior(FakeHintBehavior {
        create_error: Some(PerformanceHintError::Failed {
            operation: "createSession",
            code: -22,
        }),
        ..FakeHintBehavior::default()
    });
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(2, PERIOD_60, ms(12)));
    assert_eq!(adpf.video_step_status().session, AdpfSessionState::Failed);
}

#[test]
fn a_camera_rate_change_from_60_to_30_updates_the_target_in_the_live_session() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(3, PERIOD_60, ms(12)));
    assert!(fake.journal().target_updates.is_empty(), "цель не менялась");
    adpf.video_steps_finished(&steps(3, PERIOD_30, ms(20)));

    let journal = fake.journal();
    assert_eq!(
        journal.target_updates,
        vec![PERIOD_30.mul_f64(0.63)],
        "цель ушла один раз, а не на каждом шаге"
    );
    assert_eq!(journal.sessions_created.len(), 1, "сессия та же");
    assert_eq!(journal.reports.len(), 6);
    let status = adpf.video_step_status();
    assert_eq!(
        (status.target_updates, status.target),
        (1, Some(PERIOD_30.mul_f64(0.63)))
    );
    assert_eq!(status.last_actual, Some(ms(22)));
}

#[test]
fn disarming_closes_the_session_without_leaks_and_rearming_opens_a_fresh_one() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(4, PERIOD_60, ms(12)));
    assert_eq!(fake.journal().sessions_closed, 0);

    adpf.video_workload_changed(VideoWorkload::Idle);
    let journal = fake.journal();
    assert_eq!(journal.sessions_closed, 1, "снятие взвода закрыло сессию");
    assert_eq!(
        usize::try_from(journal.sessions_closed).expect("число"),
        journal.sessions_created.len(),
        "закрыто ровно столько, сколько создано"
    );
    let status = adpf.video_step_status();
    assert_eq!((status.session, status.target), (AdpfSessionState::Pending, None));

    // Хвост работ после снятия (слоты шагов собираются после простоя GPU) в закрытую сессию не уходит.
    adpf.video_steps_finished(&steps(3, PERIOD_60, ms(12)));
    assert_eq!(fake.journal().reports.len(), 4);

    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(2, PERIOD_30, ms(12)));
    let journal = fake.journal();
    assert_eq!(journal.sessions_created.len(), 2);
    assert_eq!(
        journal.initial_targets[1],
        PERIOD_30.mul_f64(0.63),
        "цель новой сессии — от нового периода"
    );
    drop(adpf);
    assert_eq!(
        fake.journal().sessions_closed,
        2,
        "остановка потока закрывает действующую сессию"
    );
}

#[test]
fn a_rejected_report_is_counted_and_the_session_survives() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    adpf.video_steps_finished(&steps(1, PERIOD_60, ms(12)));
    fake.set_behavior(FakeHintBehavior {
        report_error: Some(PerformanceHintError::Failed {
            operation: "reportActualWorkDuration2",
            code: -32,
        }),
        ..FakeHintBehavior::default()
    });
    adpf.video_steps_finished(&steps(3, PERIOD_60, ms(12)));
    fake.set_behavior(FakeHintBehavior::default());
    adpf.video_steps_finished(&steps(2, PERIOD_60, ms(12)));

    let status = adpf.video_step_status();
    assert_eq!((status.reports_sent, status.report_failures), (3, 3));
    assert_eq!(status.session, AdpfSessionState::Active, "сессия жива");
    assert_eq!(fake.journal().sessions_closed, 0);
}

#[test]
fn numbers_the_platform_would_refuse_are_counted_and_not_sent() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    let zero_work = VideoStepWork {
        cpu: Duration::ZERO,
        gpu: Duration::ZERO,
        ..step(0, PERIOD_60, ms(0))
    };
    let zero_period = step(1, Duration::ZERO, ms(12));
    let not_started = VideoStepWork {
        started_at: MonotonicNanos::from_nanos(0),
        ..step(2, PERIOD_60, ms(12))
    };
    adpf.video_steps_finished(&[zero_work, zero_period, not_started, step(3, PERIOD_60, ms(12))]);

    let status = adpf.video_step_status();
    assert_eq!(status.invalid_steps, 3);
    assert_eq!(status.reports_sent, 1, "годный шаг после негодных дошёл");
    assert_eq!(fake.journal().reports.len(), 1);
}

#[test]
fn while_steps_lead_the_reports_the_screen_session_is_closed_and_screen_frames_are_not_reported() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Enabled, &fake);
    // До взвода (фото-режим) экран отчитывается как раньше.
    for index in 0..4 {
        adpf.frame_presented(screen_frame(index), SCREEN_PERIOD_120);
    }
    assert_eq!(fake.journal().sessions_created.len(), 1, "сессия экрана");
    assert_eq!(fake.journal().initial_targets, vec![SCREEN_PERIOD_120.mul_f64(0.75)]);

    adpf.video_workload_changed(VideoWorkload::Armed);
    assert_eq!(
        fake.journal().sessions_closed,
        1,
        "сессия экрана закрыта: два ритма в одной сессии не живут"
    );
    let reports_before = fake.journal().reports.len();
    for index in 4..12 {
        adpf.frame_presented(screen_frame(index), SCREEN_PERIOD_120);
        adpf.gpu_timing(FrameGpuTiming {
            frame_index: index,
            gpu_duration: ms(1),
        });
    }
    adpf.video_steps_finished(&steps(5, PERIOD_60, ms(12)));
    let journal = fake.journal();
    assert_eq!(
        journal.reports.len(),
        reports_before + 5,
        "только шаги: кадры экрана не отчитывались"
    );
    assert_eq!(journal.sessions_created.len(), 2, "сессия шагов");
    assert_eq!(
        journal.initial_targets[1],
        PERIOD_60.mul_f64(0.63),
        "цель шагов не зависит от периода экрана"
    );

    // Взвод снят: сессия шагов закрыта, экран заново создаёт свою на первом кадре.
    adpf.video_workload_changed(VideoWorkload::Idle);
    assert_eq!(fake.journal().sessions_closed, 2);
    adpf.frame_presented(screen_frame(12), SCREEN_PERIOD_120);
    let journal = fake.journal();
    assert_eq!(journal.sessions_created.len(), 3);
    assert_eq!(journal.initial_targets[2], SCREEN_PERIOD_120.mul_f64(0.75));
}

#[test]
fn with_the_screen_adpf_disabled_every_session_that_was_created_gets_closed() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(hint(0.63), AdpfMode::Disabled, &fake);
    for _ in 0..3 {
        adpf.video_workload_changed(VideoWorkload::Armed);
        adpf.video_steps_finished(&steps(2, PERIOD_60, ms(12)));
        adpf.video_workload_changed(VideoWorkload::Idle);
        // Кадры экрана при выключенном ADPF экрана сессий не создают.
        adpf.frame_presented(screen_frame(0), SCREEN_PERIOD_120);
    }
    let journal = fake.journal();
    assert_eq!(journal.sessions_created.len(), 3);
    assert_eq!(journal.sessions_closed, 3);
}

#[test]
fn the_screen_reports_are_untouched_when_the_video_hint_is_off() {
    let fake = FakePerformanceHints::new(RENDER_TID);
    let mut adpf = reporter(VideoPerformanceHint::Off, AdpfMode::Enabled, &fake);
    adpf.video_workload_changed(VideoWorkload::Armed);
    for index in 0..6 {
        adpf.frame_presented(screen_frame(index), SCREEN_PERIOD_120);
    }
    // Кадры ждут GPU 3 кадра, потом уходят «только CPU»: поведение экрана не изменилось.
    assert_eq!(fake.journal().sessions_created.len(), 1);
    assert_eq!(fake.journal().reports.len(), 3);
    assert_eq!(fake.journal().sessions_closed, 0);
}
