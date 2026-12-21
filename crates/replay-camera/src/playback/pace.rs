//! Замер подачи: частота за последнюю секунду.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Окно, за которое считается частота.
const WINDOW: Duration = Duration::from_secs(1);

/// Моменты недавних подач.
#[derive(Debug, Default)]
pub(crate) struct PaceMeter {
    delivered: VecDeque<Instant>,
}

impl PaceMeter {
    /// Отмечает подачу и возвращает частоту за последнюю секунду, к/с; пока окно не набралось — по тому, что есть.
    pub(crate) fn note(&mut self, now: Instant) -> f64 {
        self.delivered.push_back(now);
        while self
            .delivered
            .front()
            .is_some_and(|&first| now.saturating_duration_since(first) > WINDOW)
        {
            self.delivered.pop_front();
        }
        let span = self
            .delivered
            .front()
            .map_or(Duration::ZERO, |&first| now.saturating_duration_since(first));
        if span.is_zero() {
            return 0.0;
        }
        #[expect(clippy::cast_precision_loss, reason = "в окне не больше сотен кадров")]
        let intervals = (self.delivered.len() - 1) as f64;
        intervals / span.as_secs_f64()
    }

    pub(crate) fn reset(&mut self) {
        self.delivered.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_is_intervals_over_the_window() {
        let mut meter = PaceMeter::default();
        let start = Instant::now();
        let mut rate = 0.0;
        for step in 0..121 {
            rate = meter.note(start + Duration::from_millis(step * 25));
        }
        assert!((rate - 40.0).abs() < 0.01, "{rate}");
    }
}
