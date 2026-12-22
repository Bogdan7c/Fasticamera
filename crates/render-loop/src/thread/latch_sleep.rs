//! Ожидание до момента «позднего захвата» кадра камеры (сессия 07).
//!
//! Чем позже поток рендера берёт кадр камеры перед сроком сдачи композитору, тем свежее
//! картинка на экране. Но ждать надо ТОЧНО: сон ОС просыпается с опозданием (дрожание
//! планировщика — десятки–сотни мкс, под нагрузкой больше), и опоздание съедает запас до
//! срока линии кадра. Поэтому ожидание в два шага:
//! 1. пока до цели дальше `spin_window`, спим (CPU свободен);
//! 2. последние `spin_window` крутим активно, перечитывая часы, — точность в единицы мкс
//!    ценой занятого ядра на это время.
//!
//! Компромисс задаётся конфигом (`present_target.latch_spin_us`): больше окно — точнее, но
//! дороже по батарее и теплу; ноль — только сон, дешевле, но захват дрожит.
//!
//! # Часы порта и предохранитель
//! Цель задана по часам порта (`sim-09`): на телефоне это настоящий `CLOCK_MONOTONIC`, в
//! настольной сборке — часы сцены, которые могут стоять или идти медленнее жизни. Поэтому предел
//! `max_wait` ограничивает ожидание ещё и по НАСТОЯЩЕМУ времени ([`StallGuard`]): на стоящих часах
//! цель не наступит никогда, а поток обязан вернуться к командам. Предохранитель взводится только
//! когда часы порта отстали от настоящих, поэтому на телефоне лишних чтений часов нет.

use std::time::{Duration, Instant};

use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::{TimeReadError, TimeSource};

/// Что ждать и как.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SleepUntil {
    /// До какого момента ждать.
    pub target: MonotonicNanos,
    /// Последние столько ожидания — активно, без сна.
    pub spin_window: Duration,
    /// Если до цели дальше этого — не ждать вовсе (защита от абсурдного срока).
    pub max_wait: Duration,
}

/// Итог ожидания. Варианты различимы: «цель уже прошла», «дождались», «отказались ждать»,
/// «часы стоят», «часы сломаны» — вызывающему важно каждое (счётчики и откаты разные).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepUntilOutcome {
    /// Цель уже прошла к моменту вызова: не ждали, опоздали на `late_by`.
    AlreadyPassed { late_by: Duration },
    /// Дождались; `overshoot` — насколько проснулись позже цели.
    Reached { overshoot: Duration },
    /// До цели дальше `max_wait`: не ждали (срок подозрителен).
    RefusedTooFar { remaining: Duration },
    /// Часы порта стоят или отстают от настоящих: прождали `max_wait` по настоящим часам и ушли,
    /// до цели по часам порта осталось `remaining`.
    Stalled { remaining: Duration },
    /// Часы не прочитались: не ждали.
    ClockFailed(TimeReadError),
}

/// Пачка итераций активного ожидания, после которой проверяется, идут ли часы порта (итерация с чтением
/// часов — десятки нс, обычное окно — сотни мкс: до конца пачки дело не доходит).
const STALL_SUSPECT_SPINS: u32 = 1 << 16;
/// Самый короткий сон ждущего на отстающих часах: меньше — и цикл превратился бы в активное ожидание.
const STALLED_SLEEP_MIN: Duration = Duration::from_millis(1);

/// Ожидание для защёлки: часы порта, сон и активная итерация. Шов нужен тестам со своими часами.
pub(super) trait LatchTimer {
    /// «Сейчас» по часам порта.
    fn now(&self) -> Result<MonotonicNanos, TimeReadError>;
    /// Сколько спать по-настоящему, если по часам порта осталось `remaining`.
    fn real_wait(&self, remaining: Duration) -> Duration;
    /// Сон ОС не меньше `duration` (может проснуться позже — дрожание планировщика).
    fn sleep(&self, duration: Duration);
    /// Одна итерация активного ожидания (подсказка процессору, без сна).
    fn spin_once(&self);
}

/// Боевое ожидание поверх порта часов.
struct PortLatchTimer<'a>(&'a dyn TimeSource);

impl LatchTimer for PortLatchTimer<'_> {
    fn now(&self) -> Result<MonotonicNanos, TimeReadError> {
        self.0.monotonic()
    }

    fn real_wait(&self, remaining: Duration) -> Duration {
        self.0.real_wait(remaining)
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn spin_once(&self) {
        std::hint::spin_loop();
    }
}

/// Предохранитель по настоящим часам для отстающих часов порта. Пока не взведён, настоящих часов не
/// читает вовсе.
#[derive(Default)]
struct StallGuard {
    armed_at: Option<Instant>,
}

impl StallGuard {
    fn arm(&mut self) {
        self.armed_at.get_or_insert_with(Instant::now);
    }

    fn expired(&self, limit: Duration) -> bool {
        self.armed_at.is_some_and(|armed_at| armed_at.elapsed() >= limit)
    }
}

/// Ждёт до `plan.target` по часам `time` (сон, затем активное ожидание последних `spin_window`).
/// Не ждёт дольше `max_wait` — ни по часам порта (отказ заранее), ни по настоящим (часы стоят).
pub fn sleep_until(plan: SleepUntil, time: &dyn TimeSource) -> SleepUntilOutcome {
    sleep_until_with(plan, &PortLatchTimer(time))
}

pub(super) fn sleep_until_with(plan: SleepUntil, timer: &impl LatchTimer) -> SleepUntilOutcome {
    let started = match timer.now() {
        Ok(now) => now,
        Err(error) => return SleepUntilOutcome::ClockFailed(error),
    };
    if started >= plan.target {
        return SleepUntilOutcome::AlreadyPassed {
            late_by: nanos_between(plan.target, started),
        };
    }
    let remaining = nanos_between(started, plan.target);
    if remaining > plan.max_wait {
        return SleepUntilOutcome::RefusedTooFar { remaining };
    }
    let mut now = started;
    let mut guard = StallGuard::default();
    // Замечено ли, что часы порта отстают: тогда вместо активного ожидания — сон.
    let mut lagging = false;
    let mut spins: u32 = 0;
    // Показание порта в начале очередной пачки итераций активного ожидания.
    let mut spin_batch_started = started;
    while now < plan.target {
        let remaining = nanos_between(now, plan.target);
        // Спим до начала окна активного ожидания, не до самой цели: проснуться позже цели из-за
        // дрожания сна — ровно то, чего избегаем. На отстающих часах не крутимся вовсе: спим.
        let sleep_for = if remaining > plan.spin_window {
            Some(remaining - plan.spin_window)
        } else {
            lagging.then_some(remaining)
        };
        let requested = sleep_for.map(|portion| {
            let wait = timer.real_wait(portion);
            let wait = if lagging {
                wait.max(STALLED_SLEEP_MIN).min(plan.max_wait)
            } else {
                wait
            };
            timer.sleep(wait);
            wait
        });
        if requested.is_none() {
            timer.spin_once();
            spins = spins.saturating_add(1);
        }
        let next = match timer.now() {
            Ok(next) => next,
            Err(error) => return SleepUntilOutcome::ClockFailed(error),
        };
        match requested {
            // Настоящие часы после сна `wait` уходят не меньше чем на `wait`: меньше — часы порта отстают.
            Some(wait) => {
                if next <= now || nanos_between(now, next) < wait {
                    lagging = true;
                    guard.arm();
                }
            }
            // Столько итераций за окно настоящие часы не делают (разве что окно задано огромным): взводим
            // предохранитель; сон вместо активного ожидания — только если порт за пачку не сдвинулся вовсе.
            None => {
                if spins.is_multiple_of(STALL_SUSPECT_SPINS) {
                    guard.arm();
                    lagging |= next == spin_batch_started;
                    spin_batch_started = next;
                }
            }
        }
        now = next;
        if now < plan.target && guard.expired(plan.max_wait) {
            return SleepUntilOutcome::Stalled {
                remaining: nanos_between(now, plan.target),
            };
        }
    }
    SleepUntilOutcome::Reached {
        overshoot: nanos_between(plan.target, now),
    }
}

/// Длительность от `earlier` до `later` (ноль, если порядок обратный).
fn nanos_between(earlier: MonotonicNanos, later: MonotonicNanos) -> Duration {
    let difference = later.as_nanos().saturating_sub(earlier.as_nanos());
    Duration::from_nanos(u64::try_from(difference).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use shell_contract::clock::BoottimeNanos;
    use shell_contract::time_source::SystemTimeSource;
    use shell_contract::time_source::fake::ManualTimeSource;

    use super::*;

    /// Поддельные часы: время двигают только сон и итерации ожидания.
    struct ScriptedTimer {
        now_nanos: Cell<i64>,
        /// Насколько сон ОС «проспал» сверх запрошенного (дрожание планировщика).
        sleep_oversleep_nanos: i64,
        /// Сколько стоит одна итерация активного ожидания.
        spin_step_nanos: i64,
        sleeps: RefCell<Vec<Duration>>,
        spins: Cell<u64>,
        fail_clock: bool,
    }

    impl ScriptedTimer {
        fn at(now_nanos: i64) -> Self {
            Self {
                now_nanos: Cell::new(now_nanos),
                sleep_oversleep_nanos: 0,
                spin_step_nanos: 1_000,
                sleeps: RefCell::new(Vec::new()),
                spins: Cell::new(0),
                fail_clock: false,
            }
        }
    }

    impl LatchTimer for ScriptedTimer {
        fn now(&self) -> Result<MonotonicNanos, TimeReadError> {
            if self.fail_clock {
                return Err(broken_clock());
            }
            Ok(MonotonicNanos::from_nanos(self.now_nanos.get()))
        }

        fn real_wait(&self, remaining: Duration) -> Duration {
            remaining
        }

        fn sleep(&self, duration: Duration) {
            self.sleeps.borrow_mut().push(duration);
            let slept = i64::try_from(duration.as_nanos()).expect("короткий сон") + self.sleep_oversleep_nanos;
            self.now_nanos.set(self.now_nanos.get() + slept);
        }

        fn spin_once(&self) {
            self.spins.set(self.spins.get() + 1);
            self.now_nanos.set(self.now_nanos.get() + self.spin_step_nanos);
        }
    }

    fn broken_clock() -> TimeReadError {
        TimeReadError {
            clock: "CLOCK_MONOTONIC",
            errno: 22,
        }
    }

    fn plan(target_nanos: i64, spin_us: u64) -> SleepUntil {
        SleepUntil {
            target: MonotonicNanos::from_nanos(target_nanos),
            spin_window: Duration::from_micros(spin_us),
            max_wait: Duration::from_millis(50),
        }
    }

    #[test]
    fn sleeps_until_the_spin_window_then_spins_to_the_target() {
        let timer = ScriptedTimer::at(0);
        // Цель через 10 мс, окно активного ожидания 500 мкс, шаг ожидания 1 мкс.
        let outcome = sleep_until_with(plan(10_000_000, 500), &timer);
        assert_eq!(
            outcome,
            SleepUntilOutcome::Reached {
                overshoot: Duration::ZERO
            }
        );
        assert_eq!(
            *timer.sleeps.borrow(),
            vec![Duration::from_micros(9_500)],
            "один сон до окна"
        );
        assert_eq!(timer.spins.get(), 500, "окно 500 мкс выкручено шагами по 1 мкс");
        assert_eq!(timer.now_nanos.get(), 10_000_000);
    }

    #[test]
    fn oversleeping_into_the_spin_window_is_absorbed_by_spinning() {
        let mut timer = ScriptedTimer::at(0);
        // Сон проспал на 300 мкс: из окна в 500 мкс осталось 200 мкс активного ожидания.
        timer.sleep_oversleep_nanos = 300_000;
        let outcome = sleep_until_with(plan(10_000_000, 500), &timer);
        assert_eq!(
            outcome,
            SleepUntilOutcome::Reached {
                overshoot: Duration::ZERO
            }
        );
        assert_eq!(timer.spins.get(), 200);
    }

    #[test]
    fn zero_spin_window_only_sleeps_and_reports_the_oversleep() {
        let mut timer = ScriptedTimer::at(0);
        timer.sleep_oversleep_nanos = 80_000;
        let outcome = sleep_until_with(plan(2_000_000, 0), &timer);
        assert_eq!(
            outcome,
            SleepUntilOutcome::Reached {
                overshoot: Duration::from_micros(80)
            }
        );
        assert_eq!(timer.spins.get(), 0, "без окна активного ожидания нет");
    }

    #[test]
    fn past_target_returns_immediately_with_lateness() {
        let timer = ScriptedTimer::at(5_000_000);
        let outcome = sleep_until_with(plan(4_000_000, 500), &timer);
        assert_eq!(
            outcome,
            SleepUntilOutcome::AlreadyPassed {
                late_by: Duration::from_millis(1)
            }
        );
        assert!(timer.sleeps.borrow().is_empty());
        assert_eq!(timer.spins.get(), 0);
    }

    #[test]
    fn target_beyond_max_wait_is_refused_without_waiting() {
        let timer = ScriptedTimer::at(0);
        let outcome = sleep_until_with(plan(60_000_000, 500), &timer);
        assert_eq!(
            outcome,
            SleepUntilOutcome::RefusedTooFar {
                remaining: Duration::from_millis(60)
            }
        );
        assert!(timer.sleeps.borrow().is_empty());
    }

    #[test]
    fn broken_clock_is_reported_not_waited_on() {
        let mut timer = ScriptedTimer::at(0);
        timer.fail_clock = true;
        assert_eq!(
            sleep_until_with(plan(1_000_000, 500), &timer),
            SleepUntilOutcome::ClockFailed(broken_clock())
        );
    }

    #[test]
    fn real_clock_reaches_a_near_target_without_waking_early() {
        let time = SystemTimeSource;
        let start = time.monotonic().expect("часы");
        let target = MonotonicNanos::from_nanos(start.as_nanos() + 3_000_000);
        let outcome = sleep_until(
            SleepUntil {
                target,
                spin_window: Duration::from_micros(500),
                max_wait: Duration::from_millis(50),
            },
            &time,
        );
        assert!(matches!(outcome, SleepUntilOutcome::Reached { .. }), "{outcome:?}");
        assert!(time.monotonic().expect("часы") >= target, "раньше цели не просыпаемся");
    }

    fn manual_time() -> std::sync::Arc<ManualTimeSource> {
        ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0))
    }

    /// Часы стоят: цель не наступает никогда, ожидание кончается по настоящим часам через `max_wait` — и когда
    /// поток начинает с долгого сна, и когда цель уже в окне активного ожидания.
    #[test]
    fn standing_port_time_releases_the_wait_after_max_wait_of_real_time() {
        for target_nanos in [10_000_000, 300_000] {
            let time = manual_time();
            let real_started = Instant::now();
            let outcome = sleep_until(plan(target_nanos, 500), &*time);
            let waited = real_started.elapsed();
            assert_eq!(
                outcome,
                SleepUntilOutcome::Stalled {
                    remaining: Duration::from_nanos(u64::try_from(target_nanos).expect("срок"))
                }
            );
            assert!(waited >= Duration::from_millis(50), "{waited:?}");
            assert!(waited < Duration::from_secs(5), "{waited:?}");
        }
    }

    /// Ожидание идёт по часам порта: пока тест не сдвинул время до цели, поток не отпускается; сдвинул — отпущен.
    #[test]
    fn wait_ends_when_port_time_reaches_the_target() {
        let time = manual_time();
        let mover = std::sync::Arc::clone(&time);
        let real_started = Instant::now();
        let advancer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            mover.advance(Duration::from_millis(10));
        });
        let outcome = sleep_until(plan(10_000_000, 500), &*time);
        advancer.join().expect("поток теста");
        assert_eq!(
            outcome,
            SleepUntilOutcome::Reached {
                overshoot: Duration::ZERO
            }
        );
        assert!(real_started.elapsed() >= Duration::from_millis(5));
        assert!(real_started.elapsed() < Duration::from_millis(50));
    }
}
