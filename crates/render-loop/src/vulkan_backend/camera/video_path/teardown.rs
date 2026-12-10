//! Снятие видеопути и закрытие кодера по частям, без блокировки потока рендера (FixB2 #14).
//!
//! Раньше стоп с хвостом и снятие взвода ждали на потоке рендера: сон по 2 мс до `STOP_TAIL_STALL` (200 мс),
//! `StepRing::drain` до 2 с, ожидание сабмитов показа. Поток в это время не рисовал кадр и не двигал видео.
//! Теперь это машины состояний, которые двигаются на каждом пробуждении потока и ни на чём не спят: ответ
//! «GPU свободен?» — это опрос (`StepRing::is_idle`), а срок ожидания — часы, а не `sleep`.
//!
//! Чистая логика без GPU: факты приходят аргументами, время — `Instant` аргументом (тесты ведут его сами).

use std::time::{Duration, Instant};

/// Ждёт, пока шаги видео закончат работу на GPU, не блокируясь: каждое пробуждение спрашивает «свободны ли?».
/// Пока ждёт, новые шаги не отправляются (иначе кольцо не освободилось бы никогда).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StepQuiesce {
    /// Когда начали ждать.
    since: Instant,
}

/// Итог очередного опроса [`StepQuiesce`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum QuiesceOutcome {
    /// Шаги ещё в полёте, срок не вышел: спросить на следующем пробуждении.
    Waiting,
    /// GPU закончил все шаги: объекты кольца можно закрывать и уничтожать.
    Idle,
    /// Срок вышел, а GPU не закончил: объекты кольца уничтожать нельзя (учтённая утечка), но и ждать больше нельзя.
    TimedOut,
}

impl StepQuiesce {
    /// Начинает ожидание в момент `now`.
    pub(in crate::vulkan_backend::camera) fn begin(now: Instant) -> Self {
        Self { since: now }
    }

    /// Очередной опрос: `steps_idle` — ответ кольца шагов без ожидания; `limit` — общий срок.
    pub(in crate::vulkan_backend::camera) fn poll(
        &self,
        steps_idle: bool,
        now: Instant,
        limit: Duration,
    ) -> QuiesceOutcome {
        if steps_idle {
            QuiesceOutcome::Idle
        } else if now.saturating_duration_since(self.since) >= limit {
            QuiesceOutcome::TimedOut
        } else {
            QuiesceOutcome::Waiting
        }
    }
}

/// Этап снятия взвода по команде `Disarm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum TeardownStage {
    /// Кодер дописывает хвост стопа (шаги идут как обычно, хвост закроет `finish_encoder_after_stop`).
    DrainingTail,
    /// Хвоста нет: ждём простоя шагов; новые шаги не отправляются.
    QuiescingSteps(StepQuiesce),
}

/// Что делать потоку на этом пробуждении после [`TeardownStage::advance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum TeardownAction {
    /// Хвост ещё дописывается.
    WaitForTail,
    /// Шаги ещё в полёте.
    WaitForSteps,
    /// Всё готово: можно закрывать кодер и разбирать путь. `steps_idle == false` — срок ожидания вышел.
    TearDown { steps_idle: bool },
}

impl TeardownStage {
    /// Начало снятия: если кодер ещё пишет хвост — ждём его, иначе сразу квиесцируем шаги.
    pub(in crate::vulkan_backend::camera) fn begin(tail_pending: bool, now: Instant) -> Self {
        if tail_pending {
            Self::DrainingTail
        } else {
            Self::QuiescingSteps(StepQuiesce::begin(now))
        }
    }

    /// Новые шаги видео в этом этапе не отправляются (кольцу нужно освободиться).
    pub(in crate::vulkan_backend::camera) fn blocks_new_steps(self) -> bool {
        matches!(self, Self::QuiescingSteps(_))
    }

    /// Двигает этап по фактам пробуждения: `tail_pending` — кодер ещё дописывает хвост, `steps_idle` — ответ кольца
    /// шагов без ожидания.
    pub(in crate::vulkan_backend::camera) fn advance(
        &mut self,
        tail_pending: bool,
        steps_idle: bool,
        now: Instant,
        limit: Duration,
    ) -> TeardownAction {
        if let Self::DrainingTail = *self {
            if tail_pending {
                return TeardownAction::WaitForTail;
            }
            *self = Self::QuiescingSteps(StepQuiesce::begin(now));
        }
        let Self::QuiescingSteps(quiesce) = *self else {
            return TeardownAction::WaitForTail;
        };
        match quiesce.poll(steps_idle, now, limit) {
            QuiesceOutcome::Waiting => TeardownAction::WaitForSteps,
            QuiesceOutcome::Idle => TeardownAction::TearDown { steps_idle: true },
            QuiesceOutcome::TimedOut => TeardownAction::TearDown { steps_idle: false },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(2);

    #[test]
    fn quiesce_waits_without_blocking_and_reports_idle_the_moment_the_gpu_is_free() {
        let start = Instant::now();
        let quiesce = StepQuiesce::begin(start);
        assert_eq!(quiesce.poll(false, start, LIMIT), QuiesceOutcome::Waiting);
        assert_eq!(
            quiesce.poll(false, start + Duration::from_millis(500), LIMIT),
            QuiesceOutcome::Waiting
        );
        assert_eq!(
            quiesce.poll(true, start + Duration::from_millis(600), LIMIT),
            QuiesceOutcome::Idle
        );
    }

    #[test]
    fn quiesce_times_out_only_when_the_limit_passed_and_the_gpu_is_still_busy() {
        let start = Instant::now();
        let quiesce = StepQuiesce::begin(start);
        assert_eq!(quiesce.poll(false, start + LIMIT, LIMIT), QuiesceOutcome::TimedOut);
        // GPU успел в последний момент: простой важнее срока (объекты закрыть можно).
        assert_eq!(quiesce.poll(true, start + LIMIT, LIMIT), QuiesceOutcome::Idle);
    }

    #[test]
    fn teardown_with_a_pending_tail_waits_for_it_and_blocks_no_steps_meanwhile() {
        let start = Instant::now();
        let mut stage = TeardownStage::begin(true, start);
        assert!(!stage.blocks_new_steps(), "хвост дописывается обычными шагами");
        assert_eq!(stage.advance(true, false, start, LIMIT), TeardownAction::WaitForTail);
        // Хвост закрыт: начинается ожидание простоя, шаги блокируются.
        let later = start + Duration::from_millis(30);
        assert_eq!(stage.advance(false, false, later, LIMIT), TeardownAction::WaitForSteps);
        assert!(stage.blocks_new_steps());
        assert_eq!(
            stage.advance(false, true, later + Duration::from_millis(5), LIMIT),
            TeardownAction::TearDown { steps_idle: true }
        );
    }

    #[test]
    fn teardown_without_a_tail_goes_straight_to_waiting_for_idle_steps() {
        let start = Instant::now();
        let mut stage = TeardownStage::begin(false, start);
        assert!(stage.blocks_new_steps());
        assert_eq!(stage.advance(false, false, start, LIMIT), TeardownAction::WaitForSteps);
    }

    #[test]
    fn the_backend_waits_are_the_exported_teardown_budgets_not_their_own_copies() {
        // Приложение ждёт снятие по `VIDEO_TEARDOWN_WORST_CASE`: сроки рендера обязаны быть теми же числами.
        assert_eq!(
            super::super::encoder_feed::STOP_TAIL_STALL,
            crate::viewfinder::VIDEO_STOP_TAIL_STALL
        );
        assert_eq!(
            super::super::step_ring::STEP_DRAIN_TIMEOUT,
            crate::viewfinder::VIDEO_STEP_DRAIN_TIMEOUT
        );
    }

    #[test]
    fn a_stuck_gpu_ends_the_teardown_with_a_timeout_instead_of_waiting_forever() {
        let start = Instant::now();
        let mut stage = TeardownStage::begin(false, start);
        assert_eq!(
            stage.advance(false, false, start + LIMIT, LIMIT),
            TeardownAction::TearDown { steps_idle: false }
        );
    }
}
