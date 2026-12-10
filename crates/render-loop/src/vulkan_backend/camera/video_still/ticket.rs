//! Билет задания видеофото: кому и когда отвечать (общий для потока рендера и хвоста HEIF на рабочем потоке).

use std::time::{Duration, Instant};

use crate::viewfinder::{StillResponder, VideoStillCaptureResult};

/// Билет задания: когда приложение создало запрос и кому ответить. Ответ уходит РОВНО один раз (потом `responder`
/// пуст).
pub(super) struct JobTicket {
    /// Начало отсчёта срока: момент создания запроса приложением
    /// ([`crate::viewfinder::VideoStillRequest::requested_at`]).
    requested_at: Instant,
    /// `None` — ответ уже отправлен (в том числе отказом по сроку); задание лишь дорабатывает GPU-хвост и
    /// освобождает ресурсы.
    responder: Option<StillResponder>,
}

impl JobTicket {
    pub(super) fn new(responder: StillResponder, requested_at: Instant) -> Self {
        Self {
            requested_at,
            responder: Some(responder),
        }
    }

    /// Отвечает, если ещё не отвечали. Ушедший получатель — не ошибка рендера.
    pub(super) fn answer(&mut self, answer: Result<VideoStillCaptureResult, String>) {
        if let Some(responder) = self.responder.take() {
            let _ = responder.send(answer);
        }
    }

    /// Ответ уже ушёл (успехом или отказом, в том числе по сроку): остаётся лишь освободить ресурсы задания.
    pub(super) fn is_answered(&self) -> bool {
        self.responder.is_none()
    }

    /// Просрочено ли задание (ответ ещё не отправлен, а срок прошёл).
    pub(super) fn is_overdue(&self, now: Instant, deadline: Duration) -> bool {
        self.responder.is_some() && now.saturating_duration_since(self.requested_at) >= deadline
    }

    /// Просроченное задание получает типизированный отказ с названием этапа `stage` (по нему сразу видно, что не
    /// двинулось). GPU-работа при этом НЕ бросается: её ресурсы живут, пока владелец не увидит её завершение.
    pub(super) fn expire_if_overdue(&mut self, now: Instant, deadline: Duration, stage: &str) {
        if !self.is_overdue(now, deadline) {
            return;
        }
        let reason = format!(
            "видеофото не завершено за {} мс от запроса на стороне рендера: этап «{stage}»",
            deadline.as_millis(),
        );
        self.answer(Err(reason));
    }

    /// Момент создания запроса приложением (для тестов срока).
    #[cfg(test)]
    pub(super) fn requested_at(&self) -> Instant {
        self.requested_at
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::vulkan_backend::camera::video_still::JOB_DEADLINE;

    fn ticket() -> (JobTicket, mpsc::Receiver<Result<VideoStillCaptureResult, String>>) {
        let (sender, receiver) = mpsc::sync_channel(1);
        (JobTicket::new(StillResponder::new(sender), Instant::now()), receiver)
    }

    /// Срок считается от старта задания; пока ответ не отправлен — задание может просрочиться.
    #[test]
    fn a_job_is_overdue_only_after_its_deadline_and_only_while_unanswered() {
        let (mut job, _receiver) = ticket();
        let started = job.requested_at();
        assert!(!job.is_overdue(started + JOB_DEADLINE - Duration::from_millis(1), JOB_DEADLINE));
        assert!(job.is_overdue(started + JOB_DEADLINE, JOB_DEADLINE));
        job.answer(Err("отказ".to_owned()));
        assert!(job.is_answered());
        assert!(
            !job.is_overdue(started + JOB_DEADLINE * 10, JOB_DEADLINE),
            "уже отвеченное задание повторно не просрочивается: отказ по сроку ушёл бы вторым ответом"
        );
    }

    /// Ровно один ответ на запрос: второй `answer` не доходит до получателя.
    #[test]
    fn a_job_answers_exactly_once() {
        let (mut job, receiver) = ticket();
        job.answer(Err("первый".to_owned()));
        job.answer(Err("второй".to_owned()));
        assert_eq!(receiver.try_recv().expect("первый ответ"), Err("первый".to_owned()));
        assert!(matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }

    /// Срок задания считается от создания запроса приложением: задание с давним запросом просрочено сразу.
    #[test]
    fn the_job_deadline_counts_from_the_request_not_from_the_start_of_gpu_work() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let requested_at = Instant::now() - JOB_DEADLINE - Duration::from_millis(10);
        let job = JobTicket::new(StillResponder::new(sender), requested_at);
        assert!(job.is_overdue(Instant::now(), JOB_DEADLINE));
    }
}
