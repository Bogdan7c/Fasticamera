//! Разрыв потока посреди сцены: что помнит поток кадров между последним кадром старого потока и первым кадром нового.
//!
//! # Зачем
//! При перевороте, холодной смене объектива и пересборке сессии камера сначала ЗАКАНЧИВАЕТ поток (`end_stream`) и лишь
//! потом начинает новый: на телефоне пауза между кадрами 350–530 мс. В момент конца никто не знает, вернётся ли камера:
//! новая может не открыться, её могло забрать другое приложение. Поэтому рекордер ждёт новый поток до срока из
//! настройки (`stream_resume_timeout_ms`): пришёл кадр — это смена камеры, сцена идёт дальше новым сегментом (E102);
//! не пришёл — отключение, сцена кончается.
//!
//! # Инварианты
//! * Срок считается от ПЕРВОГО конца потока. Повторные концы без единого кадра (откат частоты, отказ настройки) его не
//!   продлевают: иначе камера, которая никак не соберётся, держала бы сцену вечно.
//! * Ожидание кончает любой кадр новой камеры, даже тот, который в сцену не пойдёт (пауза, кадр до границы): поток
//!   вернулся — это факт о камере, а не о сцене.
//! * Отсутствие можно ПРИНЯТЬ ([`StreamBreak::accept_absence`]): вторую камеру закрывает переворот на фронтальную, и
//!   сцена идёт без неё. Тогда срока больше нет, а пришедший когда-нибудь кадр снова начинает поток как обычно.
//! * Выброшенные из очереди кадры помнятся до первого ЗАПИСАННОГО кадра нового потока: назвать их может только
//!   заголовок сегмента, который этот кадр откроет. Несколько разрывов до него складываются в один пропуск.
//!
//! Модуль ничего не решает о границе сцены и ничего не пишет: он только помнит и отвечает на вопросы.

use std::time::{Duration, Instant};

use raw_frame_stream::StreamInterruptionCause;
use raw_series::scene::FramesNotRecorded;

/// Ждёт ли рекордер новый поток.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResumeWait {
    /// Поток не кончался (или новый уже дал кадр): ждать нечего.
    NotWaiting,
    /// Поток кончился, срок ещё не вышел.
    Waiting,
    /// Поток кончился, и за срок новый не дал ни одного кадра: камера отключилась.
    Expired,
    /// Камеры нет, и сцена согласилась идти без неё: ждать без срока.
    AbsenceAccepted,
}

/// Идёт ли поток.
#[derive(Debug, Clone, Copy, Default)]
enum Presence {
    #[default]
    Flowing,
    /// Поток кончился; `since` — первый конец без кадров после него.
    Ended { since: Instant },
    /// Поток кончился, срок вышел, и сцена идёт дальше без него.
    AcceptedAbsence,
}

/// Память о разрыве потока. Пустое значение — разрыва нет.
#[derive(Debug, Default)]
pub(crate) struct StreamBreak {
    presence: Presence,
    /// Кадры сцены, выброшенные из очереди разрывами с последнего записанного кадра.
    unrecorded: Option<FramesNotRecorded>,
}

impl StreamBreak {
    /// Поток прерван. Срок ожидания начинает только КОНЕЦ потока: при обмене с тёплой камерой и перезапуске поверх
    /// идущего потока новый уже начат, и за молчанием следит обычный срок тишины рекордера.
    pub(crate) fn note_interruption(&mut self, cause: StreamInterruptionCause, now: Instant) {
        match cause {
            StreamInterruptionCause::StreamEnded => {
                if matches!(self.presence, Presence::Flowing) {
                    self.presence = Presence::Ended { since: now };
                }
            }
            StreamInterruptionCause::StreamRestarted | StreamInterruptionCause::StandbyPromoted => {}
        }
    }

    /// Пришёл кадр: поток есть, ждать больше нечего.
    pub(crate) fn note_frame_arrived(&mut self) {
        self.presence = Presence::Flowing;
    }

    /// Срок вышел, но сцена идёт дальше без этого потока: больше не спрашивать, пока он не вернётся сам.
    pub(crate) fn accept_absence(&mut self) {
        self.presence = Presence::AcceptedAbsence;
    }

    /// Ждём ли новый поток и не вышел ли срок.
    pub(crate) fn resume_wait(&self, now: Instant, timeout: Duration) -> ResumeWait {
        match self.presence {
            Presence::Flowing => ResumeWait::NotWaiting,
            Presence::Ended { since } if now.saturating_duration_since(since) >= timeout => ResumeWait::Expired,
            Presence::Ended { .. } => ResumeWait::Waiting,
            Presence::AcceptedAbsence => ResumeWait::AbsenceAccepted,
        }
    }

    /// Прибавляет кадры сцены, выброшенные разрывом, к уже названным.
    pub(crate) fn add_unrecorded(&mut self, gap: FramesNotRecorded) {
        self.unrecorded = Some(match self.unrecorded.take() {
            Some(earlier) => earlier.followed_by(gap),
            None => gap,
        });
    }

    /// Есть ли пропуск, который обязан назвать новый сегмент.
    pub(crate) fn has_unrecorded(&self) -> bool {
        self.unrecorded.is_some()
    }

    /// Отдаёт пропуск сегменту; второй раз он не назовётся.
    pub(crate) fn take_unrecorded(&mut self) -> Option<FramesNotRecorded> {
        self.unrecorded.take()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use camera_contract::frame_passport::FrameSequence;

    use super::*;

    const TIMEOUT: Duration = Duration::from_millis(300);

    fn gap(first: u64, last: u64) -> FramesNotRecorded {
        let count = NonZeroU64::new(last - first + 1).expect("непустой отрезок");
        FramesNotRecorded::new(count, FrameSequence(first), FrameSequence(last)).expect("отрезок непротиворечив")
    }

    #[test]
    fn an_ended_stream_waits_until_the_timeout_and_then_expires() {
        let started = Instant::now();
        let mut stream_break = StreamBreak::default();
        assert_eq!(stream_break.resume_wait(started, TIMEOUT), ResumeWait::NotWaiting);

        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, started);
        let just_before = started + TIMEOUT - Duration::from_millis(1);
        assert_eq!(stream_break.resume_wait(just_before, TIMEOUT), ResumeWait::Waiting);
        assert_eq!(
            stream_break.resume_wait(started + TIMEOUT, TIMEOUT),
            ResumeWait::Expired
        );
    }

    #[test]
    fn repeated_ends_without_frames_do_not_extend_the_wait() {
        let started = Instant::now();
        let mut stream_break = StreamBreak::default();
        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, started);
        stream_break.note_interruption(
            StreamInterruptionCause::StreamEnded,
            started + TIMEOUT - Duration::from_millis(1),
        );
        assert_eq!(
            stream_break.resume_wait(started + TIMEOUT, TIMEOUT),
            ResumeWait::Expired,
            "срок идёт от первого конца"
        );
    }

    #[test]
    fn a_frame_ends_the_wait_and_the_next_end_starts_a_fresh_one() {
        let started = Instant::now();
        let mut stream_break = StreamBreak::default();
        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, started);
        stream_break.note_frame_arrived();
        assert_eq!(
            stream_break.resume_wait(started + TIMEOUT * 2, TIMEOUT),
            ResumeWait::NotWaiting
        );

        let second_end = started + TIMEOUT * 2;
        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, second_end);
        assert_eq!(
            stream_break.resume_wait(second_end + Duration::from_millis(1), TIMEOUT),
            ResumeWait::Waiting,
            "второй разрыв получает свой полный срок"
        );
    }

    #[test]
    fn an_accepted_absence_never_expires_again_until_the_stream_returns() {
        let started = Instant::now();
        let mut stream_break = StreamBreak::default();
        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, started);
        stream_break.accept_absence();
        // Камера пробовала собраться и снова развалилась: сцена уже идёт без неё, новый срок не нужен.
        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, started + TIMEOUT);
        assert_eq!(
            stream_break.resume_wait(started + TIMEOUT * 10, TIMEOUT),
            ResumeWait::AbsenceAccepted
        );

        stream_break.note_frame_arrived();
        let next_end = started + TIMEOUT * 10;
        stream_break.note_interruption(StreamInterruptionCause::StreamEnded, next_end);
        assert_eq!(
            stream_break.resume_wait(next_end + TIMEOUT, TIMEOUT),
            ResumeWait::Expired,
            "вернувшийся поток ждут по общему правилу"
        );
    }

    #[test]
    fn an_interruption_that_already_has_a_new_stream_does_not_start_the_wait() {
        for cause in [
            StreamInterruptionCause::StreamRestarted,
            StreamInterruptionCause::StandbyPromoted,
        ] {
            let started = Instant::now();
            let mut stream_break = StreamBreak::default();
            stream_break.note_interruption(cause, started);
            assert_eq!(
                stream_break.resume_wait(started + TIMEOUT * 2, TIMEOUT),
                ResumeWait::NotWaiting,
                "{cause:?}"
            );
        }
    }

    #[test]
    fn gaps_of_several_breaks_add_up_and_are_named_once() {
        let mut stream_break = StreamBreak::default();
        assert!(!stream_break.has_unrecorded());
        stream_break.add_unrecorded(gap(10, 11));
        stream_break.add_unrecorded(gap(15, 15));
        // Кадр, который в сцену не пошёл, пропуск не отменяет: его ещё никто не назвал.
        stream_break.note_frame_arrived();
        assert!(stream_break.has_unrecorded());

        let named = stream_break.take_unrecorded().expect("пропуск есть");
        assert_eq!(named.count.get(), 3);
        assert_eq!((named.first_sequence.0, named.last_sequence.0), (10, 15));
        assert!(!stream_break.has_unrecorded());
        assert_eq!(stream_break.take_unrecorded(), None);
    }
}
