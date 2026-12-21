//! Тесты ядра такта на синтетическом времени: без потоков, без сна, числами.

use shell_contract::vsync::VsyncWait;

use super::*;

/// Период 10 мс: числа в тестах круглые.
const PERIOD: Duration = Duration::from_millis(10);
const P: i64 = 10_000_000;
const STARTED: i64 = 1_000_000_000;

fn core(mode: VsyncMode) -> (TickCore, Arc<VsyncSlot>, Arc<SharedCounters>) {
    let slot = Arc::new(VsyncSlot::new());
    let counters = Arc::new(SharedCounters::default());
    let core = TickCore::new(
        Arc::clone(&slot),
        mode,
        PERIOD,
        MonotonicNanos::from_nanos(STARTED),
        Arc::clone(&counters),
    );
    (core, slot, counters)
}

fn at(nanos: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(nanos)
}

/// Забирает следующий тик из ящика (без ожидания).
fn next_tick(slot: &VsyncSlot, after_sequence: u64) -> shell_contract::vsync::VsyncTick {
    match slot.wait_next(after_sequence, Duration::ZERO) {
        VsyncWait::Tick { tick, .. } => tick,
        other => panic!("тика нет: {other:?}"),
    }
}

#[test]
fn compositor_signal_becomes_a_tick_with_one_timeline() {
    let (core, slot, counters) = core(VsyncMode::CompositorWithFallback);

    assert_eq!(
        core.on_compositor_signal(at(STARTED + 3 * P)),
        CompositorSignalOutcome::Published
    );

    let tick = next_tick(&slot, 0);
    assert_eq!(tick.sequence, VsyncSlot::FIRST_SEQUENCE);
    assert_eq!(tick.vsync_id, 1);
    assert_eq!(tick.frame_time, at(STARTED + 3 * P));
    assert_eq!(tick.expected_present, at(STARTED + 4 * P), "показ через период");
    assert_eq!(tick.deadline, at(STARTED + 3 * P + P / 2), "срок — полпериода");
    assert_eq!(tick.timelines.as_slice().len(), 1, "одна линия кадра");
    assert_eq!(
        counters.snapshot(),
        VsyncCounters {
            compositor_ticks: 1,
            ..VsyncCounters::default()
        }
    );
}

#[test]
fn sequence_numbers_grow_without_gaps_across_sources() {
    let (core, slot, _) = core(VsyncMode::CompositorWithFallback);

    core.on_compositor_signal(at(STARTED + P));
    assert!(core.publish_metronome_tick(at(STARTED + 2 * P + P / 2)));
    core.on_compositor_signal(at(STARTED + 4 * P));

    assert_eq!(next_tick(&slot, 0).sequence, 3, "в ящике самый свежий тик, номер 3");
    assert_eq!(slot.counters().published, 3);
}

#[test]
fn signal_closer_than_half_a_period_is_suppressed_but_exactly_half_passes() {
    let (core, slot, counters) = core(VsyncMode::CompositorWithFallback);
    core.on_compositor_signal(at(STARTED + P));

    assert_eq!(
        core.on_compositor_signal(at(STARTED + P + P / 2 - 1)),
        CompositorSignalOutcome::SuppressedTooClose
    );
    assert_eq!(slot.counters().published, 1, "подавленный тик в ящик не попал");
    assert_eq!(
        core.on_compositor_signal(at(STARTED + P + P / 2)),
        CompositorSignalOutcome::Published
    );
    assert_eq!(
        counters.snapshot(),
        VsyncCounters {
            compositor_ticks: 2,
            metronome_ticks: 0,
            suppressed_close_ticks: 1
        }
    );
}

#[test]
fn time_going_backwards_is_suppressed_not_published() {
    let (core, slot, _) = core(VsyncMode::CompositorWithFallback);
    core.on_compositor_signal(at(STARTED + 5 * P));

    assert_eq!(
        core.on_compositor_signal(at(STARTED + 4 * P)),
        CompositorSignalOutcome::SuppressedTooClose
    );
    assert_eq!(slot.counters().published, 1);
}

#[test]
fn silent_compositor_wakes_the_metronome_only_after_one_and_a_half_periods() {
    let (core, _, _) = core(VsyncMode::CompositorWithFallback);

    assert_eq!(
        core.metronome_step(at(STARTED)),
        MetronomeStep::WaitFor(Duration::from_nanos(15_000_000))
    );
    assert_eq!(
        core.metronome_step(at(STARTED + 15_000_000 - 1)),
        MetronomeStep::WaitFor(Duration::from_nanos(1))
    );
    assert_eq!(
        core.metronome_step(at(STARTED + 15_000_000)),
        MetronomeStep::FireAt(at(STARTED + 15_000_000))
    );
}

#[test]
fn metronome_then_ticks_once_per_period_on_a_drift_free_grid() {
    let (core, slot, counters) = core(VsyncMode::CompositorWithFallback);
    let first = STARTED + 15_000_000;
    assert!(core.publish_metronome_tick(at(first)));
    assert_eq!(core.metronome_step(at(first)), MetronomeStep::WaitFor(PERIOD));

    // Поток просыпается с опозданием 1 мс каждый раз; время тиков остаётся на сетке.
    for tick_number in 1..=3 {
        let due = first + tick_number * P;
        let late_wakeup = at(due + 1_000_000);
        assert_eq!(
            core.metronome_step(late_wakeup),
            MetronomeStep::FireAt(at(due)),
            "тик {tick_number}"
        );
        assert!(core.publish_metronome_tick(at(due)));
    }
    assert_eq!(counters.snapshot().metronome_ticks, 4);
    assert_eq!(next_tick(&slot, 0).frame_time, at(first + 3 * P));
}

#[test]
fn long_sleep_gives_one_tick_now_without_a_burst() {
    let (core, _, _) = core(VsyncMode::MetronomeOnly);
    let woke_up = at(STARTED + 10 * P);

    assert_eq!(core.metronome_step(woke_up), MetronomeStep::FireAt(woke_up));
    assert!(core.publish_metronome_tick(woke_up));
    assert_eq!(
        core.metronome_step(woke_up),
        MetronomeStep::WaitFor(PERIOD),
        "пачки догоняющих тиков нет"
    );
}

#[test]
fn live_compositor_keeps_the_metronome_quiet() {
    let (core, _, counters) = core(VsyncMode::CompositorWithFallback);
    for tick_number in 1..=3 {
        core.on_compositor_signal(at(STARTED + tick_number * P));
    }

    // Последний сигнал в 3P; тишина дойдёт до полутора периодов только в 4,5P.
    assert_eq!(
        core.metronome_step(at(STARTED + 4 * P)),
        MetronomeStep::WaitFor(Duration::from_nanos(5_000_000))
    );
    assert_eq!(counters.snapshot().metronome_ticks, 0);
}

#[test]
fn compositor_returning_after_fallback_silences_the_metronome_again() {
    let (core, _, counters) = core(VsyncMode::CompositorWithFallback);
    let fallback_tick = STARTED + 15_000_000;
    assert!(core.publish_metronome_tick(at(fallback_tick)));

    // Композитор вернулся через 0,2 периода после тика метронома: его тик слишком близок и подавлен,
    // но сигнал доказал, что композитор жив.
    let comeback = fallback_tick + P / 5;
    assert_eq!(
        core.on_compositor_signal(at(comeback)),
        CompositorSignalOutcome::SuppressedTooClose
    );

    // Метроном по сетке пришёл бы в fallback_tick + P, но «тишины» уже нет: ждёт 1,5 периода от сигнала.
    assert_eq!(
        core.metronome_step(at(fallback_tick + P)),
        MetronomeStep::WaitFor(Duration::from_nanos(
            u64::try_from(comeback + 15_000_000 - (fallback_tick + P)).expect("положительное")
        ))
    );
    assert_eq!(counters.snapshot().suppressed_close_ticks, 1);
}

#[test]
fn metronome_tick_right_after_a_compositor_tick_is_suppressed() {
    let (core, slot, counters) = core(VsyncMode::CompositorWithFallback);
    core.on_compositor_signal(at(STARTED + 20 * P));

    assert!(
        !core.publish_metronome_tick(at(STARTED + 20 * P + P / 3)),
        "композитор успел первым"
    );
    assert_eq!(slot.counters().published, 1);
    assert_eq!(counters.snapshot().metronome_ticks, 0);
    assert_eq!(counters.snapshot().suppressed_close_ticks, 1);
}

#[test]
fn metronome_only_mode_ticks_from_start_and_ignores_compositor_signals() {
    let (core, slot, counters) = core(VsyncMode::MetronomeOnly);

    assert_eq!(
        core.on_compositor_signal(at(STARTED + P)),
        CompositorSignalOutcome::IgnoredInMetronomeMode
    );
    assert_eq!(slot.counters().published, 0, "сигнал игнорирован: тика нет");
    assert_eq!(
        core.metronome_step(at(STARTED)),
        MetronomeStep::WaitFor(PERIOD),
        "первый тик — через период после старта"
    );
    assert_eq!(
        core.metronome_step(at(STARTED + P)),
        MetronomeStep::FireAt(at(STARTED + P))
    );
    assert!(core.publish_metronome_tick(at(STARTED + P)));
    assert_eq!(
        counters.snapshot(),
        VsyncCounters {
            metronome_ticks: 1,
            ..VsyncCounters::default()
        }
    );
}
