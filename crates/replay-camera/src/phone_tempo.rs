//! Темп «как на телефоне» в пошаговом прогоне (E51): те же кадры теряются, ответы видеокарты опаздывают так же.
//!
//! Владелец — проигрыватель сцены: только он знает, какой метке записи отвечает метка часов прогона
//! ([`PlaybackTimeline`]). Рендер видит лишь порт [`AnswerSchedule`] с метками прогона, поток подачи — метку
//! [`PhoneQueue`] на кадре списка.
//!
//! # Инварианты
//! * Ключи записи — метки сенсора телефона; наружу (в рендер) уходят только метки часов прогона.
//! * Кадры вне отрезка и кадры подготовки расписанию не известны: их ответы учитываются по правилу «ровно».
//! * Итоги ведутся только по ответам кадров материала и только до конца материала ([`PhoneSchedule::release`]).
//! * Каждый записанный ответ отрезка попадает ровно в один счётчик итога: в срок, раньше, позже, остался в хвосте
//!   или пропущен. Два последних подводит [`PhoneSchedule::release`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use camera_source::NoticeKind;
use scene_inputs::{PhoneAnswer, PhoneTempoInputs};
use shell_contract::answer_schedule::{AnswerSchedule, AnswerTurn, PhoneTempoReport};

use crate::playback::stage::Notices;
use crate::timeline::PlaybackTimeline;

mod white;

/// Что телефон сделал с кадром в своей очереди видоискателя.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PhoneQueue {
    /// Кадр дошёл до обработки (или записи о темпе в сцене нет).
    #[default]
    Kept,
    /// Вытеснен переполнением: рендер телефона его не видел.
    Overflowed,
}

/// Что за прогон расписание отдаёт и что собирает.
#[derive(Debug, Default)]
struct Progress {
    report: PhoneTempoReport,
    /// Материал кончился: расписание молчит, итоги не растут.
    released: bool,
    /// Метки сцены кадров, чьи записанные ответы прогон уже учёл.
    accounted: BTreeSet<i64>,
    /// Самый поздний кадр сцены, на котором прогон учёл хоть один ответ: дальше него расхождений не видно.
    reached_ns: Option<i64>,
    /// Обмены о белой.
    white: white::WhiteProgress,
}

/// Расписание одного прогона.
pub(crate) struct PhoneSchedule {
    /// Метки сцены кадров основной камеры по возрастанию: место метки — номер кадра.
    frames_ns: Vec<i64>,
    /// Метка первого кадра отрезка: раньше него кадры материала не готовятся.
    first_ns: i64,
    /// Метка последнего кадра отрезка: дальше кадров не будет.
    last_ns: i64,
    answers: BTreeMap<i64, PhoneAnswer>,
    /// Обмены о белой телефона: кадр ответа → кадр указания из него.
    exchanges: BTreeMap<i64, i64>,
    timeline: PlaybackTimeline,
    notices: Notices,
    progress: Mutex<Progress>,
}

impl std::fmt::Debug for PhoneSchedule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PhoneSchedule")
            .field("frames", &self.frames_ns.len())
            .field("recorded_answers", &self.answers.len())
            .finish_non_exhaustive()
    }
}

/// Из чего собирается расписание.
pub(crate) struct ScheduleSetup {
    pub(crate) recorded: PhoneTempoInputs,
    pub(crate) frames_ns: Vec<i64>,
    pub(crate) first_ns: i64,
    pub(crate) last_ns: i64,
    pub(crate) timeline: PlaybackTimeline,
    pub(crate) notices: Notices,
    /// Чего темп не повторит в этой сцене, словами.
    pub(crate) unsupported: Vec<String>,
}

impl PhoneSchedule {
    pub(crate) fn new(setup: ScheduleSetup) -> Self {
        let ScheduleSetup {
            recorded,
            frames_ns,
            first_ns,
            last_ns,
            timeline,
            notices,
            unsupported,
        } = setup;
        for note in &unsupported {
            notices.raise("tempo.unsupported", NoticeKind::NotComparable, note.clone());
        }
        let report = PhoneTempoReport {
            notes: unsupported,
            ..PhoneTempoReport::default()
        };
        Self {
            frames_ns,
            first_ns,
            last_ns,
            answers: recorded.answers,
            exchanges: recorded.white,
            timeline,
            notices,
            progress: Mutex::new(Progress {
                report,
                ..Progress::default()
            }),
        }
    }

    /// Кадр вытеснен из очереди по записи телефона.
    pub(crate) fn note_dropped(&self) {
        self.lock().report.frames_dropped += 1;
    }

    /// Материал кончился: кадров, которых ждут придержанные ответы, уже не будет. Записанные ответы, так и не
    /// учтённые, расходятся по двум счётчикам: хвост (до их кадра учёта прогон не дошёл) и пропущенные посреди
    /// материала — это отступление. Повторный вызов ничего не меняет.
    pub(crate) fn release(&self) {
        let mut progress = self.lock();
        if progress.released {
            return;
        }
        progress.released = true;
        let (mut never_taken, mut skipped) = (0, 0);
        for (&source_ns, &answer) in &self.answers {
            if !self.in_segment(source_ns, answer) || progress.accounted.contains(&source_ns) {
                continue;
            }
            if progress.reached_ns.is_some_and(|reached| answer.taken_on_ns <= reached) {
                skipped += 1;
            } else {
                never_taken += 1;
            }
        }
        progress.report.answers_never_taken = never_taken;
        progress.report.answers_skipped = skipped;
        drop(progress);
        if skipped > 0 {
            self.deviated();
        }
        self.conclude_white();
    }

    pub(crate) fn report(&self) -> PhoneTempoReport {
        self.lock().report.clone()
    }

    /// Ответ, который прогон может повторить: и кадр-источник, и кадр учёта лежат в отрезке.
    fn in_segment(&self, source_ns: i64, answer: PhoneAnswer) -> bool {
        source_ns >= self.first_ns && answer.taken_on_ns <= self.last_ns
    }

    /// Запись телефона про ответ кадра `source_ns`, если она относится к отрезку.
    fn recorded(&self, source_ns: i64) -> Option<PhoneAnswer> {
        self.answers
            .get(&source_ns)
            .copied()
            .filter(|&answer| self.in_segment(source_ns, answer))
    }

    fn deviated(&self) {
        self.notices.raise(
            "tempo.deviation",
            NoticeKind::NotComparable,
            "темп телефона: ответ видеокарты учтён не на том кадре, что на телефоне, или не учтён (сколько — в summary.json)",
        );
    }

    fn lock(&self) -> MutexGuard<'_, Progress> {
        // Состояние меняется целиком под замком: чужая паника не оставляет его наполовину записанным.
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AnswerSchedule for PhoneSchedule {
    fn turn_of(&self, source_sensor_ns: i64) -> Option<AnswerTurn> {
        if self.lock().released {
            return None;
        }
        let source_ns = self.timeline.played_scene_time(source_sensor_ns)?;
        let answer = self.recorded(source_ns)?;
        Some(AnswerTurn {
            // Источник и кадр учёта идут в одном отрезке шкалы: интервал между ними тот же, что в записи.
            taken_on_sensor_ns: source_sensor_ns + (answer.taken_on_ns - source_ns),
            order: answer.order,
        })
    }

    fn note_taken(&self, source_sensor_ns: i64, taken_on_sensor_ns: i64) {
        let (Some(source_ns), Some(taken_ns)) = (
            self.timeline.played_scene_time(source_sensor_ns),
            self.timeline.played_scene_time(taken_on_sensor_ns),
        ) else {
            // Кадр подготовки: в материале его нет.
            return;
        };
        let Ok(source_index) = self.frames_ns.binary_search(&source_ns) else {
            return;
        };
        let taken_index = self.frames_ns.partition_point(|&frame_ns| frame_ns < taken_ns);
        let recorded = self.recorded(source_ns);
        let mut progress = self.lock();
        if progress.released {
            return;
        }
        progress.reached_ns = progress.reached_ns.max(Some(taken_ns));
        let delay = u32::try_from(taken_index.saturating_sub(source_index)).unwrap_or(u32::MAX);
        *progress.report.delays.entry(delay).or_default() += 1;
        let Some(recorded) = recorded else {
            progress.report.answers_unscheduled += 1;
            return;
        };
        progress.accounted.insert(source_ns);
        match taken_ns.cmp(&recorded.taken_on_ns) {
            std::cmp::Ordering::Equal => progress.report.answers_on_schedule += 1,
            std::cmp::Ordering::Less => {
                progress.report.answers_early += 1;
                drop(progress);
                self.deviated();
            }
            std::cmp::Ordering::Greater => {
                progress.report.answers_late += 1;
                drop(progress);
                self.deviated();
            }
        }
    }
}

#[cfg(test)]
#[path = "phone_tempo_tests.rs"]
mod tests;
