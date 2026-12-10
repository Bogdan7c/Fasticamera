//! Ограничитель повторов в журнале: отказ записи ISP видоискателя, который повторяется на каждом кадре (60 раз в
//! секунду), пишется один раз на смену причины, а потом не чаще раза в [`REPEAT_PERIOD`] (с числом пропущенных).
//!
//! Зачем: после сбоя разборки видеоцепочки видоискатель оставался чёрным и каждый кадр писал одно и то же
//! предупреждение (находка телефона 10.12, сессия video 11a). Журнал, забитый одной строкой, прячет причины, которые
//! появились позже. Счётчик отказов (`isp_record_failures`) при этом считает КАЖДЫЙ кадр: диагностика не теряет
//! фактов, ограничивается только текст журнала.
//!
//! Чистая логика без GPU и без часов: время приходит параметром, поэтому тест не спит.

use std::time::{Duration, Instant};

/// Как часто повторяется одна и та же причина в журнале.
const REPEAT_PERIOD: Duration = Duration::from_secs(5);

/// Что делать с очередным отказом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FailureReport {
    /// Писать в журнал; `suppressed_since_last` — сколько повторов той же причины пропущено с прошлой записи.
    Log { suppressed_since_last: u64 },
    /// Не писать: эта причина уже в журнале недавно.
    Skip,
}

/// Состояние ограничителя: последняя записанная причина и момент записи.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct RepeatedFailureGate {
    last_reason: Option<String>,
    last_logged_at: Option<Instant>,
    suppressed: u64,
}

impl RepeatedFailureGate {
    /// Очередной отказ с причиной `reason` в момент `now`.
    pub(in crate::vulkan_backend::camera) fn note_failure(&mut self, reason: &str, now: Instant) -> FailureReport {
        let same_reason = self.last_reason.as_deref() == Some(reason);
        let repeat_due = self
            .last_logged_at
            .is_none_or(|at| now.saturating_duration_since(at) >= REPEAT_PERIOD);
        if same_reason && !repeat_due {
            self.suppressed += 1;
            return FailureReport::Skip;
        }
        let suppressed_since_last = std::mem::take(&mut self.suppressed);
        self.last_reason = Some(reason.to_owned());
        self.last_logged_at = Some(now);
        FailureReport::Log { suppressed_since_last }
    }

    /// Кадр записан успешно: следующий отказ — новое событие и пишется сразу, даже с прежней причиной.
    pub(in crate::vulkan_backend::camera) fn note_success(&mut self) {
        self.last_reason = None;
        self.last_logged_at = None;
        self.suppressed = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REASON: &str = "видеоцепочка не записана";

    #[test]
    fn the_first_failure_is_logged_and_the_repeats_within_the_period_are_skipped() {
        let mut gate = RepeatedFailureGate::default();
        let start = Instant::now();
        assert_eq!(
            gate.note_failure(REASON, start),
            FailureReport::Log {
                suppressed_since_last: 0
            }
        );
        for frame in 1..=60_u32 {
            // 60 кадров в секунду: все повторы в пределах периода пропускаются.
            let at = start + Duration::from_millis(u64::from(frame) * 16);
            assert_eq!(gate.note_failure(REASON, at), FailureReport::Skip, "кадр {frame}");
        }
    }

    #[test]
    fn after_the_period_the_same_reason_is_logged_again_with_the_number_of_skipped_repeats() {
        let mut gate = RepeatedFailureGate::default();
        let start = Instant::now();
        let _ = gate.note_failure(REASON, start);
        for frame in 1..=10_u32 {
            let _ = gate.note_failure(REASON, start + Duration::from_millis(u64::from(frame) * 16));
        }
        assert_eq!(
            gate.note_failure(REASON, start + REPEAT_PERIOD),
            FailureReport::Log {
                suppressed_since_last: 10
            }
        );
    }

    #[test]
    fn a_different_reason_is_logged_at_once() {
        let mut gate = RepeatedFailureGate::default();
        let start = Instant::now();
        let _ = gate.note_failure(REASON, start);
        assert_eq!(
            gate.note_failure("другая причина", start + Duration::from_millis(16)),
            FailureReport::Log {
                suppressed_since_last: 0
            },
            "новая причина не прячется за старой"
        );
    }

    #[test]
    fn the_stats_count_every_failed_frame_but_report_a_steady_failure_to_the_log_once() {
        use crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats;

        let mut stats = ViewfinderStats::new(4);
        let start = Instant::now();
        let mut logged = 0_u32;
        for frame in 0..60_u32 {
            let at = start + Duration::from_millis(u64::from(frame) * 16);
            if matches!(
                stats.note_isp_record_failure(REASON.to_owned(), at),
                FailureReport::Log { .. }
            ) {
                logged += 1;
            }
        }
        assert_eq!(logged, 1, "60 кадров с одной причиной дают одну запись журнала");
        assert_eq!(
            stats.counters_mut().isp_record_failures,
            60,
            "счётчик считает каждый кадр: диагностика не теряет фактов"
        );
        assert_eq!(stats.counters_mut().last_isp_failure.as_deref(), Some(REASON));
    }

    #[test]
    fn a_recorded_frame_makes_the_next_failure_a_new_event() {
        let mut gate = RepeatedFailureGate::default();
        let start = Instant::now();
        let _ = gate.note_failure(REASON, start);
        gate.note_success();
        assert_eq!(
            gate.note_failure(REASON, start + Duration::from_millis(16)),
            FailureReport::Log {
                suppressed_since_last: 0
            },
            "после восстановления тот же отказ снова пишется"
        );
    }
}
