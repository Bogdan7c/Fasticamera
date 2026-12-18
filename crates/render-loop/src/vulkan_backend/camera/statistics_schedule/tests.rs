//! Тесты расписания статистики: период, новый поток, скрытые кадры, требование «каждый кадр», нет потребителей.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала"
)]

use super::*;
use crate::vulkan_backend::camera::white_balance::test_support::{frame, new_stream};

const COMPUTE: StatisticsPlan = StatisticsPlan::Compute;
const SKIP: StatisticsPlan = StatisticsPlan::Skip;

fn schedule(every_n_frames: u32) -> StatisticsSchedule {
    StatisticsSchedule::new(NonZeroU32::new(every_n_frames).expect("период не нулевой"))
}

fn periodic() -> StatisticsNeeds {
    StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::Periodic),
        cover: ColdStartCover::Showing,
    }
}

/// Решения на `count` кадрах одного потока, начиная с кадра `from`.
fn plans(
    schedule: &mut StatisticsSchedule,
    stream: &Arc<StreamPassport>,
    from: i64,
    count: i64,
    needs: StatisticsNeeds,
) -> Vec<StatisticsPlan> {
    (from..from + count)
        .map(|index| schedule.decide(&frame(stream, index), needs).gpu)
        .collect()
}

#[test]
fn every_fourth_frame_computes_statistics_and_counters_add_up() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    let plans = plans(&mut schedule, &stream, 0, 12, periodic());
    let expected = [COMPUTE, SKIP, SKIP, SKIP];
    assert_eq!(plans[..4], expected);
    assert_eq!(plans[4..8], expected);
    assert_eq!(plans[8..], expected);
    let diagnostics = schedule.diagnostics();
    assert_eq!(
        (
            diagnostics.every_n_frames,
            diagnostics.requested,
            diagnostics.skipped_by_period
        ),
        (4, 3, 9)
    );
}

#[test]
fn period_one_computes_every_frame() {
    let mut schedule = schedule(1);
    let stream = new_stream();
    assert!(
        plans(&mut schedule, &stream, 0, 5, periodic())
            .iter()
            .all(|plan| *plan == COMPUTE)
    );
}

#[test]
fn without_a_consumer_statistics_are_never_computed_and_nothing_is_counted() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    let none = StatisticsNeeds {
        auto_exposure: None,
        cover: ColdStartCover::Showing,
    };
    let decisions: Vec<_> = (0..8)
        .map(|index| schedule.decide(&frame(&stream, index), none))
        .collect();
    assert!(
        decisions
            .iter()
            .all(|decision| decision.gpu == SKIP && !decision.ae_receives())
    );
    let diagnostics = schedule.diagnostics();
    assert_eq!((diagnostics.requested, diagnostics.skipped_by_period), (0, 0));
    // Даже скрытые холодным стартом кадры статистику без потребителя не получают: она стоит тока.
    let hidden_without_consumer = StatisticsNeeds {
        auto_exposure: None,
        cover: ColdStartCover::HidingFrames,
    };
    assert_eq!(schedule.decide(&frame(&stream, 8), hidden_without_consumer).gpu, SKIP);
}

#[test]
fn a_new_stream_restarts_the_schedule_and_its_first_frame_computes() {
    let mut schedule = schedule(4);
    let first = new_stream();
    assert_eq!(plans(&mut schedule, &first, 0, 2, periodic()), [COMPUTE, SKIP]);
    // Кадр 2 прежнего потока был бы «пропустить»; новый поток обязан дать статистику сразу.
    let second = new_stream();
    assert_eq!(
        plans(&mut schedule, &second, 0, 5, periodic()),
        [COMPUTE, SKIP, SKIP, SKIP, COMPUTE]
    );
}

#[test]
fn hidden_frames_compute_every_frame_then_the_period_counts_from_the_last_one() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    let hidden = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::Periodic),
        cover: ColdStartCover::HidingFrames,
    };
    assert_eq!(plans(&mut schedule, &stream, 0, 3, hidden), [COMPUTE; 3]);
    assert_eq!(
        plans(&mut schedule, &stream, 3, 4, periodic()),
        [SKIP, SKIP, SKIP, COMPUTE],
        "после скрытия период отсчитывается от последнего скрытого кадра"
    );
}

#[test]
fn ae_every_frame_demand_computes_without_shifting_the_steady_period() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    let every_frame = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::EveryFrame(EveryFrameReason::ColdStart)),
        cover: ColdStartCover::Showing,
    };
    // Кадр 0 — по периоду (первый кадр потока), кадры 1–2 — по требованию AE.
    let mut all = plans(&mut schedule, &stream, 0, 1, periodic());
    all.extend(plans(&mut schedule, &stream, 1, 2, every_frame));
    all.extend(plans(&mut schedule, &stream, 3, 2, periodic()));
    assert_eq!(all, [COMPUTE, COMPUTE, COMPUTE, SKIP, COMPUTE]);
    // Периодный кадр пришёл на 4-й от нулевого (как если бы AE ничего не форсировал), а не от последнего форсированного.
    let diagnostics = schedule.diagnostics();
    assert_eq!((diagnostics.requested, diagnostics.skipped_by_period), (4, 1));
}

#[test]
fn only_computed_frames_are_handed_to_the_consumer() {
    let mut schedule = schedule(2);
    let stream = new_stream();
    let decisions: Vec<_> = (0..4)
        .map(|index| schedule.decide(&frame(&stream, index), periodic()))
        .collect();
    let received: Vec<_> = decisions.iter().map(|decision| decision.ae_receives()).collect();
    assert_eq!(received, [true, false, true, false]);
}

#[test]
fn the_schedule_does_not_depend_on_the_color_calibration_of_the_stream() {
    let mut schedule = schedule(4);
    let calibrated = new_stream();
    let uncalibrated = Arc::new(StreamPassport {
        color_calibration: Vec::new(),
        ..(*calibrated).clone()
    });
    assert_eq!(
        plans(&mut schedule, &uncalibrated, 0, 5, periodic()),
        [COMPUTE, SKIP, SKIP, SKIP, COMPUTE],
        "поток без цветовой калибровки получает статистику для AE так же"
    );
}

#[test]
fn hidden_presentation_maps_to_hiding_cover_and_shown_to_showing() {
    assert_eq!(
        ColdStartCover::of_presentation(IspPresentation::Show),
        ColdStartCover::Showing
    );
    assert_eq!(
        ColdStartCover::of_presentation(IspPresentation::HideUntilColorKnown),
        ColdStartCover::HidingFrames
    );
}

// ---- Смена периода на ходу (FR39, настройка «Metering Rate») ----

fn set_period(schedule: &mut StatisticsSchedule, every_n_frames: u32) {
    schedule.set_period(NonZeroU32::new(every_n_frames).expect("период не нулевой"));
}

/// Номера кадров, на которых посчитана статистика.
fn computed_frames(plans: &[StatisticsPlan], first_frame: usize) -> Vec<usize> {
    plans
        .iter()
        .enumerate()
        .filter(|(_, plan)| **plan == COMPUTE)
        .map(|(offset, _)| first_frame + offset)
        .collect()
}

#[test]
fn shrinking_the_period_mid_cycle_computes_on_the_next_frame_and_then_follows_the_new_period() {
    let mut schedule = schedule(15);
    let stream = new_stream();
    // Кадр 0 — замер, дальше пропуски; на кадре 5 период уменьшают до 2 (с замера прошло 5 кадров).
    let before = plans(&mut schedule, &stream, 0, 5, periodic());
    assert_eq!(computed_frames(&before, 0), [0]);
    set_period(&mut schedule, 2);
    assert_eq!(schedule.diagnostics().every_n_frames, 2);
    let after = plans(&mut schedule, &stream, 5, 7, periodic());
    assert_eq!(
        computed_frames(&after, 5),
        [5, 7, 9, 11],
        "ближайший кадр — замер (прошло больше нового периода), дальше — каждый 2-й"
    );
}

#[test]
fn growing_the_period_mid_cycle_waits_the_new_period_from_the_last_computed_frame() {
    let mut schedule = schedule(2);
    let stream = new_stream();
    // Замеры на 0, 2, 4; на кадре 5 период увеличивают до 15: следующий замер — через 15 кадров от кадра 4.
    let before = plans(&mut schedule, &stream, 0, 5, periodic());
    assert_eq!(computed_frames(&before, 0), [0, 2, 4]);
    set_period(&mut schedule, 15);
    let after = plans(&mut schedule, &stream, 5, 30, periodic());
    assert_eq!(
        computed_frames(&after, 5),
        [19, 34],
        "следующий замер на 19-м кадре (4 + 15), потом через каждые 15"
    );
}

#[test]
fn a_period_change_does_not_reset_the_counter_so_no_extra_computation_appears() {
    // Два расписания видят одни и те же кадры; второму за кадр до замера «меняют» период на тот же. Замеры совпадают.
    let stream = new_stream();
    let mut untouched = schedule(4);
    let mut touched = schedule(4);
    let untouched_plans = plans(&mut untouched, &stream, 0, 3, periodic());
    let _ = plans(&mut touched, &stream, 0, 3, periodic());
    set_period(&mut touched, 4);
    let untouched_rest = plans(&mut untouched, &stream, 3, 9, periodic());
    let touched_rest = plans(&mut touched, &stream, 3, 9, periodic());
    assert_eq!(untouched_plans, [COMPUTE, SKIP, SKIP]);
    assert_eq!(touched_rest, untouched_rest, "смена на то же значение ритм не сдвигает");
    assert_eq!(computed_frames(&touched_rest, 3), [4, 8]);
}

#[test]
fn every_frame_period_computes_on_every_following_frame_and_counters_follow() {
    let mut schedule = schedule(15);
    let stream = new_stream();
    let _ = plans(&mut schedule, &stream, 0, 3, periodic()); // замер 1 + 2 пропуска
    set_period(&mut schedule, 1);
    let after = plans(&mut schedule, &stream, 3, 6, periodic());
    assert!(
        after.iter().all(|plan| *plan == COMPUTE),
        "период 1 — замер на каждом кадре: {after:?}"
    );
    let diagnostics = schedule.diagnostics();
    assert_eq!(
        (
            diagnostics.every_n_frames,
            diagnostics.requested,
            diagnostics.skipped_by_period
        ),
        (1, 7, 2)
    );
}

#[test]
fn forced_every_frame_demand_ignores_the_period_and_does_not_reset_the_counter_on_a_change() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    let every_frame = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::EveryFrame(EveryFrameReason::ColdStart)),
        cover: ColdStartCover::Showing,
    };
    // Кадр 0 — замер по периоду, кадры 1–2 форсированы (при периоде 4 это были бы пропуски).
    let mut all = plans(&mut schedule, &stream, 0, 1, periodic());
    all.extend(plans(&mut schedule, &stream, 1, 2, every_frame));
    // Период меняют на 6 посреди форсированного участка: форсированные кадры его не замечают.
    set_period(&mut schedule, 6);
    all.extend(plans(&mut schedule, &stream, 3, 2, every_frame));
    assert_eq!(all, [COMPUTE; 5], "форсированные кадры считаются при любом периоде");
    // Счётчик тикал на них как на обычных: от замера на кадре 0 прошло 5 кадров, новый период 6 → замер на кадре 6.
    let rest = plans(&mut schedule, &stream, 5, 3, periodic());
    assert_eq!(
        rest,
        [SKIP, COMPUTE, SKIP],
        "кадр 5 пропуск, кадр 6 — замер по новому периоду от кадра 0"
    );
}

#[test]
fn a_forced_frame_on_a_due_tick_keeps_the_steady_rhythm_as_documented_by_invariant_three() {
    // Характеристика инварианта 3: форсированный кадр, пришедшийся на момент замера по периоду, сбрасывает счётчик так
    // же, как обычный замер, — ритм продолжается от него, а не «съезжает».
    let mut schedule = schedule(4);
    let stream = new_stream();
    let every_frame = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::EveryFrame(EveryFrameReason::ColdStart)),
        cover: ColdStartCover::Showing,
    };
    let mut all = plans(&mut schedule, &stream, 0, 1, periodic()); // 0: замер
    all.extend(plans(&mut schedule, &stream, 1, 4, every_frame)); // 1–4: форсировано, кадр 4 — срок по периоду
    all.extend(plans(&mut schedule, &stream, 5, 4, periodic())); // 5–8
    assert_eq!(
        all,
        [COMPUTE, COMPUTE, COMPUTE, COMPUTE, COMPUTE, SKIP, SKIP, SKIP, COMPUTE]
    );
}

#[test]
fn a_period_raised_while_no_consumer_ticked_still_computes_the_first_frame_with_a_consumer() {
    let mut schedule = schedule(2);
    let stream = new_stream();
    // Новый поток начался без потребителя (вендорский AE или AE ещё не поднят): расписание перезапущено, но не тикало.
    let none = StatisticsNeeds {
        auto_exposure: None,
        cover: ColdStartCover::Showing,
    };
    assert_eq!(schedule.decide(&frame(&stream, 0), none).gpu, SKIP);
    // Период увеличили, потом потребитель появился: его первый кадр обязан получить статистику, а не ждать период.
    set_period(&mut schedule, 15);
    assert_eq!(
        plans(&mut schedule, &stream, 1, 3, periodic()),
        [COMPUTE, SKIP, SKIP],
        "первый кадр с потребителем — замер при любом периоде"
    );
}

// ---- вердикт кадра: причина «посчитано» называется тем же расчётом, что и решение ----

use StatisticsReason::{AfterPreflash, ColdStart, Periodic, Preflash, StreamStart};

fn verdicts(
    schedule: &mut StatisticsSchedule,
    stream: &Arc<StreamPassport>,
    from: i64,
    count: i64,
    needs: StatisticsNeeds,
) -> Vec<StatisticsVerdict> {
    (from..from + count)
        .map(|index| schedule.decide(&frame(stream, index), needs).verdict)
        .collect()
}

#[test]
fn the_period_names_why_each_frame_was_computed_or_skipped() {
    let mut schedule = schedule(3);
    let stream = new_stream();
    assert_eq!(
        verdicts(&mut schedule, &stream, 0, 7, periodic()),
        [
            StatisticsVerdict::Computed(StreamStart),
            StatisticsVerdict::SkippedByPeriod,
            StatisticsVerdict::SkippedByPeriod,
            StatisticsVerdict::Computed(Periodic),
            StatisticsVerdict::SkippedByPeriod,
            StatisticsVerdict::SkippedByPeriod,
            StatisticsVerdict::Computed(Periodic),
        ]
    );
}

#[test]
fn the_verdict_and_the_plan_never_disagree_and_the_decision_carries_the_period_it_was_made_with() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    set_period(&mut schedule, 2);
    for index in 0..6 {
        let decision = schedule.decide(&frame(&stream, index), periodic());
        let computed = matches!(decision.verdict, StatisticsVerdict::Computed(_));
        assert_eq!(computed, decision.gpu == COMPUTE, "кадр {index}: {decision:?}");
        assert_eq!(decision.period.get(), 2, "решение несёт период, с которым принято");
    }
    let diagnostics = schedule.diagnostics();
    assert_eq!(diagnostics.requested + diagnostics.skipped_by_period, 6);
}

#[test]
fn hidden_frames_are_named_cover_and_force_every_frame_demand_is_named_by_its_own_reason() {
    let mut schedule = schedule(4);
    let stream = new_stream();
    // Кадр 0 нового потока: его причина — начало потока, даже если AE уже просит «каждый кадр» из-за холодного старта.
    let cold_start = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::EveryFrame(EveryFrameReason::ColdStart)),
        cover: ColdStartCover::Showing,
    };
    assert_eq!(
        verdicts(&mut schedule, &stream, 0, 3, cold_start),
        [
            StatisticsVerdict::Computed(StreamStart),
            StatisticsVerdict::Computed(ColdStart),
            StatisticsVerdict::Computed(ColdStart),
        ]
    );
    let hidden = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::Periodic),
        cover: ColdStartCover::HidingFrames,
    };
    assert_eq!(
        verdicts(&mut schedule, &stream, 3, 2, hidden),
        [StatisticsVerdict::Computed(StatisticsReason::ColdStartCover); 2]
    );
    // Предвспышка называется первой, даже когда кадры скрыты: движку снимков важна именно она.
    let preflash_hidden = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::EveryFrame(EveryFrameReason::Preflash)),
        cover: ColdStartCover::HidingFrames,
    };
    let after = StatisticsNeeds {
        auto_exposure: Some(StatisticsDemand::EveryFrame(EveryFrameReason::AfterPreflash)),
        cover: ColdStartCover::Showing,
    };
    assert_eq!(
        verdicts(&mut schedule, &stream, 5, 1, preflash_hidden),
        [StatisticsVerdict::Computed(Preflash)]
    );
    assert_eq!(
        verdicts(&mut schedule, &stream, 6, 1, after),
        [StatisticsVerdict::Computed(AfterPreflash)]
    );
}

#[test]
fn without_a_consumer_the_verdict_is_not_needed_and_still_names_the_period() {
    let mut schedule = schedule(5);
    let stream = new_stream();
    let none = StatisticsNeeds {
        auto_exposure: None,
        cover: ColdStartCover::HidingFrames,
    };
    let decision = schedule.decide(&frame(&stream, 0), none);
    assert_eq!(decision.verdict, StatisticsVerdict::NotNeeded);
    assert_eq!(decision.period.get(), 5);
    assert_eq!(decision.gpu, SKIP);
}

#[test]
fn a_scene_start_makes_the_next_frame_compute_statistics_whatever_the_period_phase() {
    // Период 4: после вычисленного кадра идут три пропуска. Начало сцены перезапускает отсчёт: ближайший кадр считает.
    let mut schedule = schedule(4);
    let stream = new_stream();
    assert_eq!(plans(&mut schedule, &stream, 0, 2, periodic()), [COMPUTE, SKIP]);
    schedule.restart_for_scene_start();
    assert_eq!(
        plans(&mut schedule, &stream, 2, 5, periodic()),
        [COMPUTE, SKIP, SKIP, SKIP, COMPUTE],
        "первый кадр сцены считает, дальше обычный ритм периода"
    );
    // Заданный период остаётся: сброс не меняет настройку человека.
    assert_eq!(schedule.diagnostics().every_n_frames, 4);
}
