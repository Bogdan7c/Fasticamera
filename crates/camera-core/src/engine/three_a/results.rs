//! Результаты кадров, таймеры и жизненный цикл потока для 3A.
//!
//! Результат кадра попадает: в «последний результат» снимка (только если кадр новее — разовые
//! результаты идут по невытесняемой полосе ящика и могут обгонять старые результаты потока,
//! поэтому порядок определяет `frame_number`, а не приход), исполнителям, и, если это кадр
//! серии, в сбор серии.

use std::time::{Duration, Instant};

use camera_contract::capture_result::CaptureResultMeta;
use camera_contract::three_a::{AeState, RequestOrigin};

use super::super::CameraEngine;
use crate::event::CameraEvent;
use crate::three_a_control::PlanRefresh;
use crate::three_a_status::{BracketFailure, LastThreeAResult};

impl CameraEngine {
    /// Результат кадра текущей сессии.
    pub(in crate::engine) fn observe_three_a_result(&mut self, result: &CaptureResultMeta, now: Instant) {
        let origin = result.three_a.origin;
        if origin == RequestOrigin::Unknown {
            self.three_a.counters.results_with_unknown_origin += 1;
        }
        // Учёт без выборки: каждый результат, независимо от того, успеет ли кто-то прочитать статус.
        self.three_a.counters.results_observed += 1;
        if result.three_a.ae_state.is_some_and(|state| state != AeState::Inactive) {
            self.three_a.counters.results_with_hal_ae_active += 1;
        }
        self.record_last_three_a_result(result);
        // Покадровая лента вокруг кадра со вспышкой (диагностика 14d): результаты паузы и ожидания.
        if self.flash.in_progress() {
            tracing::debug!(
                target: super::super::LOG_TARGET,
                frame_number = result.frame_number.0,
                timestamp = ?result.sensor_timestamp,
                ?origin,
                exposure = ?result.exposure_time,
                iso = ?result.sensitivity_iso,
                flash = ?result.three_a.flash,
                "результат в ленте вспышки"
            );
        }
        self.three_a.exposure.observe_result(result);
        if let Some((request, outcome)) = self.three_a.focus.observe_result(result) {
            if self
                .three_a
                .focus_settle_deadline
                .is_some_and(|(waited, _)| waited == request)
            {
                self.three_a.focus_settle_deadline = None;
            }
            self.events.push(CameraEvent::FocusSettled { request, outcome });
        }
        if let RequestOrigin::Burst { burst, index } = origin {
            self.collect_bracket_frame(burst, index, result);
        }
        if let RequestOrigin::FlashStill { shot } = origin {
            self.collect_flash_result(shot, result, now);
        }
        // Журнал: повтор состояний нового файла (FR36) и вид фокуса после результата.
        self.journal_on_result_frame();
    }

    fn record_last_three_a_result(&mut self, result: &CaptureResultMeta) {
        let is_newer = self
            .three_a
            .last_result
            .is_none_or(|last| result.frame_number >= last.frame_number);
        if !is_newer {
            return;
        }
        self.three_a.last_result = Some(LastThreeAResult {
            frame_number: result.frame_number,
            sensor_timestamp: result.sensor_timestamp,
            origin: result.three_a.origin,
            af_state: result.three_a.af_state,
            ae_state: result.three_a.ae_state,
            focus_distance_diopters: result.three_a.focus_distance_diopters,
            scene_flicker: result.three_a.scene_flicker,
            exposure_time: result.exposure_time,
            sensitivity_iso: result.sensitivity_iso,
        });
    }

    /// Исполнители получили решение со стороны (пробуждение [`crate::ThreeAWaker`]): наш AE
    /// (08a) или трекер фокуса (задел, решение 69). Спрашиваем **обоих** (без короткого
    /// замыкания: каждый должен забрать своё новое решение), запрос перестраивается один раз
    /// и только если хоть один план действительно изменился.
    pub fn refresh_three_a(&mut self, now: Instant) {
        if self.poisoned {
            return;
        }
        // Ответ источника белой приходит тем же толчком, что и предложения AE.
        self.poll_white_answer();
        self.flush_white_events();
        // Замеры предвспышки приходят тем же пробуждением, что и предложения AE.
        self.poll_flash_samples(now);
        // Пока идёт снимок со вспышкой, экспозицию держит он: решения AE догонятся при возврате в `Idle`.
        let exposure = if self.flash.in_progress() {
            PlanRefresh::Unchanged
        } else {
            self.three_a.exposure.refresh()
        };
        let focus = self.three_a.focus.refresh();
        // Рендер мог сообщить, что сцена под точкой тапа сменилась (решение 241).
        let point_released = self.poll_point_obsolete();
        if point_released || exposure == PlanRefresh::Changed || focus == PlanRefresh::Changed {
            self.reconcile(now);
        }
    }

    /// Сработали таймеры 3A: итог тапа и результаты серии.
    pub(in crate::engine) fn fire_three_a_timers(&mut self, now: Instant) {
        if let Some((request, _)) = self.three_a.focus_settle_deadline.filter(|(_, due)| now >= *due) {
            self.three_a.focus_settle_deadline = None;
            if let Some(outcome) = self.three_a.focus.settle_timed_out(request) {
                self.three_a.counters.focus_timeouts += 1;
                self.journal.focus_settled(request, outcome);
                self.events.push(CameraEvent::FocusSettled { request, outcome });
                self.note_focus_state();
            }
        }
        if self
            .three_a
            .bracket
            .as_ref()
            .and_then(|run| run.deadline())
            .is_some_and(|due| now >= due)
        {
            self.fail_bracket(BracketFailure::ResultsTimedOut);
        }
        self.fire_flash_timers(now);
    }

    /// Поток закончился (сессия закрыта, камера потеряна, запрос остановлен): всё, что
    /// относилось к нему, забыто. Исполнители сбрасываются, поэтому тап, оставшийся в
    /// намерении, после восстановления запустится заново.
    pub(in crate::engine) fn end_three_a_stream(&mut self) {
        self.fail_bracket(BracketFailure::SessionLost);
        self.fail_flash_stream_ended();
        self.three_a.focus_settle_deadline = None;
        self.three_a.announced_adjustments.clear();
        // «Последний результат» принадлежит потоку. Номера кадров у каждой сессии свои и после смены
        // камеры начинаются заново, а сравнение «новее» идёт по номеру кадра: без сброса результаты нового
        // потока отбрасывались бы как «старые», и последним навсегда оставался кадр прежней камеры
        // (14d: пол запроса фонарика отставал на секунды, ширик не снимал со вспышкой).
        self.three_a.last_result = None;
        self.three_a.focus.reset_for_new_stream();
        self.three_a.exposure.reset_for_new_stream();
        // Запроса больше нет — рендеру не на что подтягивать кадр.
        self.three_a.exposure_directive.withdraw_applied();
        // Заявка белой, которой служил этот поток, переиздаётся: ответ прежнего потока станет чужим.
        self.end_white_stream();
    }

    /// Срок ожидания результатов серии из конфига.
    pub(super) fn bracket_result_timeout(&self) -> Duration {
        Duration::from_millis(self.config.three_a.bracket_result_timeout_ms)
    }
}
