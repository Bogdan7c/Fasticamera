//! Часы идущей сцены для таймера на экране: считают только время записи, пауза не идёт в счёт.
//!
//! Время приходит параметром (`Instant`), поэтому тесты не спят.

use std::time::{Duration, Instant};

/// Секундомер с паузой.
#[derive(Debug, Clone, Copy)]
pub struct SceneStopwatch {
    /// Накоплено до последней паузы.
    accumulated: Duration,
    /// С какого момента идёт текущий отрезок; `None` — на паузе.
    running_since: Option<Instant>,
}

impl SceneStopwatch {
    /// Запускает отсчёт в момент `now`.
    pub fn started_at(now: Instant) -> Self {
        Self {
            accumulated: Duration::ZERO,
            running_since: Some(now),
        }
    }

    pub fn pause_at(&mut self, now: Instant) {
        if let Some(since) = self.running_since.take() {
            self.accumulated += now.saturating_duration_since(since);
        }
    }

    pub fn resume_at(&mut self, now: Instant) {
        if self.running_since.is_none() {
            self.running_since = Some(now);
        }
    }

    /// Сколько записано к моменту `now`.
    pub fn elapsed_at(&self, now: Instant) -> Duration {
        self.accumulated
            + self
                .running_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_time_is_not_counted_and_resume_continues_from_the_same_total() {
        let start = Instant::now();
        let mut watch = SceneStopwatch::started_at(start);
        assert_eq!(watch.elapsed_at(start + Duration::from_secs(2)), Duration::from_secs(2));
        watch.pause_at(start + Duration::from_secs(2));
        assert_eq!(watch.elapsed_at(start + Duration::from_secs(9)), Duration::from_secs(2));
        watch.resume_at(start + Duration::from_secs(9));
        assert_eq!(
            watch.elapsed_at(start + Duration::from_secs(10)),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn repeated_pause_and_resume_change_nothing() {
        let start = Instant::now();
        let mut watch = SceneStopwatch::started_at(start);
        watch.resume_at(start + Duration::from_secs(1));
        watch.pause_at(start + Duration::from_secs(2));
        watch.pause_at(start + Duration::from_secs(5));
        assert_eq!(watch.elapsed_at(start + Duration::from_secs(7)), Duration::from_secs(2));
    }
}
