//! Прореживание отсчётов по времени: вход классификатора ориентации остаётся на своих 50 Гц,
//! даже если платформа гонит акселерометр быстрее.
//!
//! Зачем: сцена включает акселерометр на 400 Гц отдельной регистрацией. Android обычно ведёт датчик на
//! самой быстрой запрошенной частоте, и другие подписчики того же датчика могут получать события
//! чаще, чем просили. Классификатор ориентации считает по времени датчика (выдержка, гистерезис), а не
//! по числу отсчётов, но нагрузка и «те же 50 Гц» должны быть гарантированы, а не предположены.
//!
//! Правило (сетка сроков): у потребителя есть «срок» очередного отсчёта; отсчёт проходит, если пришёл не
//! раньше срока минус допуск, где допуск — доля периода `100 − процент`. После прохода срок сдвигается на
//! период (сетка, а не «период от последнего прошедшего»), поэтому поток 400 Гц даёт ровно 50 Гц, а
//! обычное дрожание настоящих 50 Гц (отсчёт на несколько миллисекунд раньше срока) не выбрасывает отсчёты.
//! Если поток молчал дольше периода, сетка ставится заново от пришедшего отсчёта.

use std::time::Duration;

use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::SensorRate;

/// Какую долю периода должен выдерживать потребитель между отсчётами, проценты (`1..=100`): отсчёт может
/// прийти раньше срока не больше чем на `100 − процент` периода (100 — строго не раньше срока).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinIntervalPercent(u32);

/// Процент вне `1..=100`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("доля периода {0}%: допустимо 1..=100")]
pub struct MinIntervalPercentError(pub u32);

impl MinIntervalPercent {
    pub fn new(percent: u32) -> Result<Self, MinIntervalPercentError> {
        if (1..=100).contains(&percent) {
            Ok(Self(percent))
        } else {
            Err(MinIntervalPercentError(percent))
        }
    }

    pub const fn percent(self) -> u32 {
        self.0
    }
}

/// Решение по очередному отсчёту.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinningDecision {
    /// Отдать потребителю.
    Pass,
    /// Слишком рано относительно сетки сроков — не отдавать.
    Skip,
}

/// Прореживатель: помнит срок следующего отсчёта.
#[derive(Debug, Clone)]
pub struct SampleThinner {
    period_nanos: i64,
    tolerance_nanos: i64,
    /// Срок очередного отсчёта; `None` — ещё ничего не проходило.
    next_due_nanos: Option<i64>,
}

impl SampleThinner {
    /// Прореживатель для потребителя, которому нужна частота `rate`; `min_interval_percent` задаёт допуск
    /// раннего прихода (см. [`MinIntervalPercent`]).
    pub fn for_rate(rate: SensorRate, min_interval_percent: MinIntervalPercent) -> Self {
        let period = rate.sampling_period();
        let period_nanos = duration_nanos(period);
        let tolerance = period * (100 - min_interval_percent.percent()) / 100;
        Self {
            period_nanos,
            tolerance_nanos: duration_nanos(tolerance),
            next_due_nanos: None,
        }
    }

    /// Решает судьбу отсчёта с меткой `time`. Первый отсчёт проходит всегда.
    pub fn admit(&mut self, time: BoottimeNanos) -> ThinningDecision {
        let now = time.as_nanos();
        let Some(due) = self.next_due_nanos else {
            self.next_due_nanos = Some(now.saturating_add(self.period_nanos));
            return ThinningDecision::Pass;
        };
        if now.saturating_add(self.tolerance_nanos) < due {
            return ThinningDecision::Skip;
        }
        let on_grid = due.saturating_add(self.period_nanos);
        // Пауза длиннее периода: сетка слишком отстала, ставим заново от этого отсчёта.
        let next = if now.saturating_add(self.tolerance_nanos) >= on_grid {
            now.saturating_add(self.period_nanos)
        } else {
            on_grid
        };
        self.next_due_nanos = Some(next);
        ThinningDecision::Pass
    }
}

fn duration_nanos(duration: Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn rate(hertz: u32) -> SensorRate {
        SensorRate::new(NonZeroU32::new(hertz).expect("частота"))
    }

    fn percent(value: u32) -> MinIntervalPercent {
        MinIntervalPercent::new(value).expect("допустимый процент")
    }

    /// Сколько отсчётов дошло из потока с периодом `period_us` за `seconds` секунд.
    fn passed_from_stream(thinner: &mut SampleThinner, period_us: i64, seconds: i64) -> usize {
        let total = seconds * 1_000_000 / period_us;
        (0..total)
            .filter(|index| {
                thinner.admit(BoottimeNanos::from_nanos(index * period_us * 1000)) == ThinningDecision::Pass
            })
            .count()
    }

    #[test]
    fn a_400_hz_stream_is_thinned_to_exactly_the_requested_50_hz() {
        let mut thinner = SampleThinner::for_rate(rate(50), percent(75));
        let passed = passed_from_stream(&mut thinner, 2_500, 2);
        assert!((99..=101).contains(&passed), "прошло {passed}");
    }

    #[test]
    fn a_true_50_hz_stream_passes_unchanged() {
        let mut thinner = SampleThinner::for_rate(rate(50), percent(75));
        assert_eq!(passed_from_stream(&mut thinner, 20_000, 2), 100);
    }

    #[test]
    fn jitter_of_a_50_hz_stream_does_not_drop_samples() {
        let mut thinner = SampleThinner::for_rate(rate(50), percent(75));
        // Интервалы 17 и 23 мс вперемешку (дрожание ±3 мс вокруг 20): каждый отсчёт в пределах допуска 5 мс от срока.
        let mut time_ns = 0_i64;
        let mut passed = 0;
        for index in 0..100 {
            time_ns += if index % 2 == 0 { 17_000_000 } else { 23_000_000 };
            if thinner.admit(BoottimeNanos::from_nanos(time_ns)) == ThinningDecision::Pass {
                passed += 1;
            }
        }
        assert_eq!(passed, 100);
    }

    #[test]
    fn the_first_sample_passes_and_an_early_one_is_skipped_until_the_tolerance_window() {
        let mut thinner = SampleThinner::for_rate(rate(50), percent(75));
        assert_eq!(thinner.admit(BoottimeNanos::from_nanos(1_000)), ThinningDecision::Pass);
        // Срок 20 мс после первого, допуск 5 мс: 14,999999 мс рано, 15 мс уже можно.
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(1_000 + 14_999_999)),
            ThinningDecision::Skip
        );
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(1_000 + 15_000_000)),
            ThinningDecision::Pass
        );
    }

    #[test]
    fn a_skipped_sample_does_not_move_the_grid() {
        let mut thinner = SampleThinner::for_rate(rate(50), percent(100));
        assert_eq!(thinner.admit(BoottimeNanos::from_nanos(0)), ThinningDecision::Pass);
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(10_000_000)),
            ThinningDecision::Skip
        );
        // Без допуска срок строго 20 мс от прошедшего нулевого, а не от отброшенного десятого.
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(19_999_999)),
            ThinningDecision::Skip
        );
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(20_000_000)),
            ThinningDecision::Pass
        );
    }

    #[test]
    fn a_pause_longer_than_the_period_restarts_the_grid_from_the_sample_after_it() {
        let mut thinner = SampleThinner::for_rate(rate(50), percent(75));
        assert_eq!(thinner.admit(BoottimeNanos::from_nanos(0)), ThinningDecision::Pass);
        // Датчик молчал секунду, дальше идёт поток 400 Гц: сетка от 1 с, а не догоняет 50 пропущенных сроков.
        let after_pause = 1_000_000_000;
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(after_pause)),
            ThinningDecision::Pass
        );
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(after_pause + 2_500_000)),
            ThinningDecision::Skip
        );
        assert_eq!(
            thinner.admit(BoottimeNanos::from_nanos(after_pause + 15_000_000)),
            ThinningDecision::Pass
        );
    }

    #[test]
    fn percent_outside_one_to_hundred_is_refused() {
        assert_eq!(MinIntervalPercent::new(0), Err(MinIntervalPercentError(0)));
        assert_eq!(MinIntervalPercent::new(101), Err(MinIntervalPercentError(101)));
        assert_eq!(MinIntervalPercent::new(75).map(MinIntervalPercent::percent), Ok(75));
    }
}
