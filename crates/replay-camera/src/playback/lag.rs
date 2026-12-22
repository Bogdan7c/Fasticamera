//! Отставание подачи от темпа сцены: когда о нём сказать и когда снять пометку.
//!
//! Метки кадров внутри потока не сдвигаются никогда (E161): по их интервалам приложение видит потери камеры. Пока оно
//! берёт кадры быстрее сцены, отставание уходит само (сроки прошли, кадры идут подряд); если ровно в темпе сцены —
//! стоит, о чём и говорит пометка. С нуля отсчёт начинается с новым потоком: виток, пауза, перенастройка.

use std::time::{Duration, Instant};

use camera_source::NoticeKind;
use shell_contract::time_source::TimeSource;

use super::feeder::Feeder;
use crate::journal::StreamRole;

/// Пороги из настроек, переведённые в миллисекунды кадра идущего отрезка.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LagLimits {
    /// Отставание больше этого — отставание.
    pub(crate) threshold_ms: f64,
    /// Сколько отставать подряд, прежде чем сказать.
    pub(crate) notice_after: Duration,
}

/// Что делать после поданного кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum LagVerdict {
    Quiet,
    /// Сказать (или повторить с новым числом), что подача отстаёт.
    Behind,
    /// Догнали: снять пометку.
    CaughtUp,
}

/// Наблюдение за отставанием одной позиции.
#[derive(Debug, Default)]
pub(crate) struct LagWatch {
    behind_since: Option<Instant>,
    said_at: Option<Instant>,
}

impl LagWatch {
    /// Подан кадр с отставанием `lag_ms`.
    pub(crate) fn note(&mut self, now: Instant, lag_ms: f64, limits: LagLimits) -> LagVerdict {
        if lag_ms <= limits.threshold_ms {
            let said = self.said_at.is_some();
            *self = Self::default();
            return if said { LagVerdict::CaughtUp } else { LagVerdict::Quiet };
        }
        let behind_since = *self.behind_since.get_or_insert(now);
        let long_enough = now.saturating_duration_since(behind_since) >= limits.notice_after;
        // Число в пометке обновляется не чаще порога: каждая смена текста — строка журнала.
        let silent_long = self
            .said_at
            .is_none_or(|said| now.saturating_duration_since(said) >= limits.notice_after);
        if long_enough && silent_long {
            self.said_at = Some(now);
            return LagVerdict::Behind;
        }
        LagVerdict::Quiet
    }
}

/// Ключ пометки: у каждой самостоятельной позиции своя.
fn notice_key(role: StreamRole) -> Option<&'static str> {
    match role {
        StreamRole::Primary => Some("pace.lag"),
        StreamRole::Secondary => Some("pace.lag.secondary"),
        // Тёплая темпа не подаёт и чужую пометку не трогает.
        StreamRole::Standby => None,
    }
}

impl Feeder {
    /// Забывает набранное отставание и снимает пометку: пауза, новый поток, конец материала.
    pub(super) fn forget_lag(&mut self) {
        self.lag = LagWatch::default();
        if let Some(key) = notice_key(self.role) {
            self.stage.notices.clear(key);
        }
    }

    /// После поданного кадра: ставит или снимает пометку об отставании.
    pub(super) fn watch_lag(&mut self, run: usize, lag_ms: f64) {
        let Some(key) = notice_key(self.role) else {
            return;
        };
        // Вторая рядом с основной своего отсчёта не имеет: идёт за её отрезком, о темпе говорит основная.
        if self.followed_offset.is_some() {
            return;
        }
        let fps = self.source.run(run).map_or(0, |run| run.recorded_fps());
        if fps == 0 {
            return;
        }
        let config = &self.stage.config;
        let limits = LagLimits {
            threshold_ms: 1_000.0 / f64::from(fps) * f64::from(config.lag_threshold_frames),
            notice_after: config.lag_notice_after,
        };
        // Под водителем настоящее время ничего не говорит: срок отставания идёт по его часам.
        let measured_at = if self.is_stepped() {
            self.stage.time.instant()
        } else {
            Instant::now()
        };
        match self.lag.note(measured_at, lag_ms, limits) {
            LagVerdict::Quiet => {}
            LagVerdict::Behind => self.stage.notices.raise(
                key,
                NoticeKind::Pace,
                format!("отстаёт на {lag_ms:.0} мс: диск/ПК не успевает"),
            ),
            LagVerdict::CaughtUp => self.stage.notices.clear(key),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: LagLimits = LagLimits {
        threshold_ms: 10.0,
        notice_after: Duration::from_millis(500),
    };

    /// Кадры каждые 10 мс с отставанием `lag(номер)`; возвращает все не тихие решения с номером кадра.
    fn run(frames: u32, lag: impl Fn(u32) -> f64) -> Vec<(u32, LagVerdict)> {
        let start = Instant::now();
        let mut watch = LagWatch::default();
        (0..frames)
            .map(|frame| {
                let now = start + Duration::from_millis(u64::from(frame) * 10);
                (frame, watch.note(now, lag(frame), LIMITS))
            })
            .filter(|(_, verdict)| *verdict != LagVerdict::Quiet)
            .collect()
    }

    #[test]
    fn a_short_hiccup_is_not_named_and_a_long_lag_is_named_until_it_ends() {
        assert_eq!(run(100, |frame| if frame < 40 { 50.0 } else { 0.0 }), []);
        let said = run(130, |frame| if frame < 120 { 50.0 } else { 0.0 });
        assert_eq!(
            said,
            [
                (50, LagVerdict::Behind),
                (100, LagVerdict::Behind),
                (120, LagVerdict::CaughtUp)
            ]
        );
    }
}
