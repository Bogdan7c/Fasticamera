//! Тесты такта с настоящими потоками и часами: подписка, метроном, остановка, повторная подписка.
//!
//! Проверяются границы, которые не зависят от нагрузки машины (нижние пределы времени, счётчики),
//! а не точные моменты пробуждения потоков.

use std::time::{Duration, Instant};

use shell_contract::vsync::{VsyncTick, VsyncWait};

use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::time_source::{SystemTimeSource, TimeSource};

use super::*;
use crate::test_support::manual_time;

/// 200 Гц: период 5 мс, тесты быстрые.
const FAST_MILLIHERTZ: u32 = 200_000;
/// 1 Гц: период 1 с — метроном за время теста не проснётся.
const SLOW_MILLIHERTZ: u32 = 1_000;
const WAIT_LIMIT: Duration = Duration::from_secs(5);

fn vsync(millihertz: u32, mode: VsyncMode) -> (DesktopVsync, MonotonicReader) {
    let time = SystemTimeSource::shared();
    let config = VsyncConfig {
        refresh_rate: RefreshRate::from_millihertz(millihertz).expect("частота"),
        mode,
    };
    (DesktopVsync::new(config, Arc::clone(&time)), MonotonicReader::new(time))
}

/// Такт только метронома на ручных часах с частотой `millihertz`.
fn manual_vsync(millihertz: u32) -> (DesktopVsync, Arc<ManualTimeSource>) {
    let time = manual_time(3_600_000_000_000);
    let config = VsyncConfig {
        refresh_rate: RefreshRate::from_millihertz(millihertz).expect("частота"),
        mode: VsyncMode::MetronomeOnly,
    };
    (DesktopVsync::new(config, time.clone()), time)
}

/// Настоящее время, за которое стоящий метроном успел бы сделать много проб часов.
const STANDING_WAIT: Duration = Duration::from_millis(60);

/// Ждёт, пока в подписке накопится `count` тиков подряд; возвращает их (с пропусками, если поток рендера «отстал»).
fn collect_ticks(subscription: &VsyncSubscription, count: usize) -> Vec<VsyncTick> {
    let deadline = Instant::now() + WAIT_LIMIT;
    let mut ticks: Vec<VsyncTick> = Vec::new();
    let mut after = VsyncSlot::NOTHING_SEEN;
    while ticks.len() < count && Instant::now() < deadline {
        if let VsyncWait::Tick { tick, .. } = subscription.wait_next(after, Duration::from_millis(100)) {
            after = tick.sequence;
            ticks.push(tick);
        }
    }
    ticks
}

#[test]
fn refresh_rate_gives_the_period_and_zero_is_a_typed_error() {
    assert_eq!(
        RefreshRate::from_millihertz(60_000).expect("частота").period(),
        Duration::from_nanos(16_666_666)
    );
    assert_eq!(
        RefreshRate::from_millihertz(144_000).expect("частота").period(),
        Duration::from_nanos(6_944_444)
    );
    assert_eq!(RefreshRate::from_millihertz(0), Err(InvalidRefreshRate));
    assert_eq!(
        RefreshRate::from_millihertz(59_940).expect("частота").millihertz(),
        59_940
    );
}

#[test]
fn metronome_only_mode_ticks_without_any_compositor_and_never_faster_than_the_period() {
    let (desktop, clock) = vsync(FAST_MILLIHERTZ, VsyncMode::MetronomeOnly);
    let period_nanos = 5_000_000;
    let before = clock.now().as_nanos();

    let subscription = desktop.start_vsync().expect("подписка");
    let ticks = collect_ticks(&subscription, 5);

    assert!(ticks.len() >= 5, "метроном дал только {} тиков", ticks.len());
    assert!(
        ticks[0].frame_time.as_nanos() >= before + period_nanos,
        "первый тик не раньше периода после старта"
    );
    for pair in ticks.windows(2) {
        assert!(pair[1].sequence > pair[0].sequence);
        assert!(
            pair[1].frame_time.as_nanos() - pair[0].frame_time.as_nanos() >= period_nanos,
            "ближе периода тиков нет"
        );
    }
    let counters = desktop.counters();
    assert!(counters.metronome_ticks >= 5);
    assert_eq!(counters.compositor_ticks, 0);
}

#[test]
fn silent_compositor_makes_the_fallback_metronome_start_after_one_and_a_half_periods() {
    let (desktop, clock) = vsync(FAST_MILLIHERTZ, VsyncMode::CompositorWithFallback);
    let before = clock.now().as_nanos();

    let subscription = desktop.start_vsync().expect("подписка");
    let ticks = collect_ticks(&subscription, 2);

    assert!(!ticks.is_empty(), "запасной метроном не запустился");
    assert!(
        ticks[0].frame_time.as_nanos() >= before + 7_500_000,
        "первый запасной тик не раньше 1,5 периода тишины"
    );
    let counters = desktop.counters();
    assert!(counters.metronome_ticks >= 1);
    assert_eq!(counters.compositor_ticks, 0);
}

#[test]
fn compositor_signals_become_ticks_and_the_metronome_stays_silent_while_they_come() {
    let (desktop, clock) = vsync(SLOW_MILLIHERTZ, VsyncMode::CompositorWithFallback);
    let feed = desktop.feed();
    let subscription = desktop.start_vsync().expect("подписка");
    let now = clock.now().as_nanos();

    let reports: Vec<FeedReport> = (0..3)
        .map(|index| feed.frame_shown(MonotonicNanos::from_nanos(now + index * 1_000_000_000)))
        .collect();

    assert!(reports.iter().all(|report| *report
        == FeedReport {
            subscriptions: 1,
            published: 1,
            suppressed: 0
        }));
    let ticks = collect_ticks(&subscription, 1);
    assert_eq!(ticks[0].sequence, 3, "ящик хранит самый свежий из трёх тиков");
    assert_eq!(
        ticks[0].expected_present.as_nanos(),
        now + 2_000_000_000 + 1_000_000_000
    );
    assert_eq!(
        desktop.counters(),
        VsyncCounters {
            compositor_ticks: 3,
            metronome_ticks: 0,
            suppressed_close_ticks: 0
        }
    );
    assert_eq!(subscription.counters().published, 3);
}

#[test]
fn two_signals_closer_than_half_a_period_give_one_tick_and_one_suppression() {
    let (desktop, clock) = vsync(SLOW_MILLIHERTZ, VsyncMode::CompositorWithFallback);
    let feed = desktop.feed();
    let _subscription = desktop.start_vsync().expect("подписка");
    let now = clock.now().as_nanos();

    feed.frame_shown(MonotonicNanos::from_nanos(now));
    let second = feed.frame_shown(MonotonicNanos::from_nanos(now + 100_000_000));

    assert_eq!(
        second,
        FeedReport {
            subscriptions: 1,
            published: 0,
            suppressed: 1
        }
    );
    assert_eq!(desktop.counters().suppressed_close_ticks, 1);
}

#[test]
fn signal_without_a_subscription_is_a_counted_no_op() {
    let (desktop, _) = vsync(SLOW_MILLIHERTZ, VsyncMode::CompositorWithFallback);

    let report = desktop.feed().frame_shown(MonotonicNanos::from_nanos(1));

    assert_eq!(report, FeedReport::default());
    assert_eq!(desktop.counters(), VsyncCounters::default());
}

#[test]
fn dropping_the_subscription_stops_the_metronome_and_the_feed_forgets_it_then_resubscribe_works() {
    let (desktop, _) = vsync(FAST_MILLIHERTZ, VsyncMode::MetronomeOnly);
    let feed = desktop.feed();
    let subscription = desktop.start_vsync().expect("подписка");
    assert!(!collect_ticks(&subscription, 1).is_empty());

    drop(subscription);

    let ticks_at_stop = desktop.counters().metronome_ticks;
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(
        desktop.counters().metronome_ticks,
        ticks_at_stop,
        "после остановки поток тиков не даёт"
    );
    assert_eq!(
        feed.frame_shown(MonotonicNanos::from_nanos(1)).subscriptions,
        0,
        "мёртвая подписка забыта"
    );

    let second = desktop.start_vsync().expect("повторная подписка");
    let ticks = collect_ticks(&second, 1);
    assert!(!ticks.is_empty(), "новая подписка тикает");
    // Номера новой подписки идут с единицы: у неё свой ящик, и номер не может превышать число её публикаций.
    assert!(ticks[0].sequence >= VsyncSlot::FIRST_SEQUENCE);
    assert!(ticks[0].sequence <= second.counters().published);
}

/// Часы приложения стоят (заморозка) — обычных тиков нет, сколько бы настоящего времени ни прошло; за 1 нс до срока тика нет;
/// в срок — один тик.
#[test]
fn the_metronome_follows_the_application_clock_and_stands_with_it() {
    // 100 Гц: период 10 мс по часам приложения.
    let (desktop, time) = manual_vsync(100_000);
    let period = Duration::from_millis(10);
    let subscription = desktop.start_vsync().expect("подписка");

    std::thread::sleep(STANDING_WAIT);
    assert_eq!(
        desktop.counters().metronome_ticks,
        0,
        "на стоящих часах тиков быть не должно"
    );
    time.advance(period - Duration::from_nanos(1));
    std::thread::sleep(STANDING_WAIT);
    assert_eq!(desktop.counters().metronome_ticks, 0, "за 1 нс до срока тика нет");

    time.advance(Duration::from_nanos(1));
    assert_eq!(collect_ticks(&subscription, 1).len(), 1, "в срок тик есть");
    std::thread::sleep(STANDING_WAIT);
    assert_eq!(desktop.counters().metronome_ticks, 1, "часы стоят — второго тика нет");
}

/// Прыжок часов (предельный темп, точный шаг) — один тик «сейчас», а не пачка пропущенных, и в том числе прыжок
/// ровно на два периода (кадр сцены 30 к/с при такте 60 Гц).
#[test]
fn a_clock_jump_gives_one_tick_and_no_burst() {
    let (desktop, time) = manual_vsync(100_000);
    let subscription = desktop.start_vsync().expect("подписка");
    time.advance(Duration::from_millis(10));
    assert_eq!(collect_ticks(&subscription, 1).len(), 1);

    for (jumps_before, jump) in [(1, Duration::from_millis(20)), (2, Duration::from_millis(500))] {
        time.advance(jump);
        std::thread::sleep(STANDING_WAIT);
        assert_eq!(
            desktop.counters().metronome_ticks,
            jumps_before + 1,
            "прыжок на {jump:?} дал не один тик"
        );
    }
}

/// Часы стоят — рендер всё равно получает тики «перерисуй» с тем же временем; пошли — снова обычные тики.
#[test]
fn a_standing_clock_keeps_redrawing_the_same_moment() {
    let (vsync, time) = manual_vsync(100_000);
    let subscription = vsync.start_vsync().expect("такт");
    let standing = time.monotonic().expect("часы теста");

    let redraws = collect_ticks(&subscription, 3);
    assert!(redraws.iter().all(|tick| tick.frame_time == standing), "{redraws:?}");
    assert_eq!(vsync.counters().metronome_ticks, 0, "время не шло — обычных тиков нет");

    time.advance(Duration::from_millis(10));
    std::thread::sleep(STANDING_WAIT);
    assert_eq!(vsync.counters().metronome_ticks, 1);
}
