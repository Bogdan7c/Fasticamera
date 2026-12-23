//! Обмены о белой в темпе телефона: на каких кадрах рендеру виден вопрос и указание из ответа.
//!
//! Часть расписания прогона ([`PhoneSchedule`]): метки записи и часов прогона сопоставляет тот же проигрыватель,
//! отступления ложатся в тот же отчёт.
//!
//! # Инварианты
//! * Каждый записанный обмен отрезка попадает ровно в один счётчик итога: в срок, ответа нет, указание не на своём
//!   кадре или кадры прогон не готовил. Подводит [`PhoneSchedule::release`].
//! * Обмен, начатый телефоном до отрезка, в итоги не входит: порт этого вопроса не видел.

use std::collections::{BTreeMap, BTreeSet};

use camera_source::NoticeKind;
use shell_contract::white_schedule::{WhiteExchangeSchedule, WhiteExchangeTurn, WhiteTempoReport};

use super::PhoneSchedule;

/// Что прогон сделал с обменами о белой. Все метки — метки сцены.
#[derive(Debug, Default)]
pub(super) struct WhiteProgress {
    /// Кадры, на которых прогон ответил на заявку.
    answered: BTreeSet<i64>,
    /// Кадр ответа → кадр, на котором рендер увидел указание из него.
    seen: BTreeMap<i64, i64>,
    /// Самый поздний кадр, который рендер прогона готовил.
    reached_ns: Option<i64>,
    requests_never_shown: u64,
}

impl WhiteProgress {
    /// Расходит записанные обмены отрезка по счётчикам. `recorded` — кадр ответа → кадр указания у телефона.
    pub(super) fn conclude(
        &self,
        recorded: &BTreeMap<i64, i64>,
        segment: std::ops::RangeInclusive<i64>,
    ) -> WhiteTempoReport {
        let mut report = WhiteTempoReport {
            requests_never_shown: self.requests_never_shown,
            ..WhiteTempoReport::default()
        };
        let passed = |frame_ns: i64| self.reached_ns.is_some_and(|reached| frame_ns <= reached);
        for (&answered_on, &seen_on) in recorded.range(segment) {
            let count = if !self.answered.contains(&answered_on) {
                if passed(answered_on) {
                    &mut report.answers_missing
                } else {
                    &mut report.exchanges_never_reached
                }
            } else {
                match self.seen.get(&answered_on) {
                    Some(&seen) if seen == seen_on => &mut report.exchanges_on_schedule,
                    Some(_) => &mut report.directives_off_schedule,
                    None if passed(seen_on) => &mut report.directives_off_schedule,
                    None => &mut report.exchanges_never_reached,
                }
            };
            *count += 1;
        }
        report
    }
}

impl PhoneSchedule {
    /// Подводит итоги обменов; отступление получает пометку.
    pub(super) fn conclude_white(&self) {
        let mut progress = self.lock();
        let report = progress.white.conclude(&self.exchanges, self.first_ns..=self.last_ns);
        progress.report.white = report;
        drop(progress);
        if report.answers_missing > 0 || report.directives_off_schedule > 0 {
            self.notices.raise(
                "tempo.white",
                NoticeKind::NotComparable,
                "темп телефона: обмен о белой прошёл не на тех кадрах, что на телефоне (сколько — в summary.json)",
            );
        }
    }
}

impl WhiteExchangeSchedule for PhoneSchedule {
    fn exchange_answered_on(&self, frame_sensor_ns: i64) -> Option<WhiteExchangeTurn> {
        // Кадр подготовки в материале не значится: вопросов на нём рендер не видит.
        let frame_ns = self.timeline.played_scene_time(frame_sensor_ns)?;
        {
            let mut progress = self.lock();
            if !progress.released {
                progress.white.reached_ns = progress.white.reached_ns.max(Some(frame_ns));
            }
        }
        let seen_on = *self.exchanges.get(&frame_ns)?;
        Some(WhiteExchangeTurn {
            answered_on_sensor_ns: frame_sensor_ns,
            // Оба кадра идут в одном отрезке шкалы: интервал между ними тот же, что в записи.
            seen_on_sensor_ns: frame_sensor_ns + (seen_on - frame_ns),
        })
    }

    fn note_answered(&self, frame_sensor_ns: i64) {
        let Some(frame_ns) = self.timeline.played_scene_time(frame_sensor_ns) else {
            return;
        };
        let mut progress = self.lock();
        if !progress.released {
            progress.white.answered.insert(frame_ns);
        }
    }

    fn note_seen(&self, answered_on_sensor_ns: i64, seen_on_sensor_ns: i64) {
        let (Some(answered_on), Some(seen_on)) = (
            self.timeline.played_scene_time(answered_on_sensor_ns),
            self.timeline.played_scene_time(seen_on_sensor_ns),
        ) else {
            return;
        };
        let mut progress = self.lock();
        if !progress.released {
            progress.white.seen.insert(answered_on, seen_on);
        }
    }

    fn note_request_never_shown(&self) {
        let mut progress = self.lock();
        if !progress.released {
            progress.white.requests_never_shown += 1;
        }
    }
}
