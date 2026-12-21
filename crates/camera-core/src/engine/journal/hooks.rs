//! Точки входа `CameraEngine` в журнал: где движок сообщает приёмнику, что запрос принят, фокус сменился, пришёл
//! результат кадра. Остальные крючки (команды, точка тапа, итог фокуса) стоят у своих владельцев и однострочны.

use camera_contract::capabilities::FrameDuration;
use camera_contract::request_ticket::RequestTicket;
use frame_journal::record::{FocusPlanRecord, FocusProgressRecord};

use super::{
    FocusView, LastResultAnchor, PlanFacts, RequestLine, RequestSubmission, StandingTickets, SubmissionContext,
    translate,
};
use crate::backend::SessionGeneration;
use crate::backend_standby::StandbySlotId;
use crate::engine::three_a::PlannedRequest;
use crate::engine::{CameraEngine, LiveSession, RepeatingRequest};
use crate::request_controls::FocusPlan;
use crate::three_a_status::FocusProgress;
use camera_contract::three_a::PointOfInterest;

/// Номинальная длительность кадра потока сессии, нс.
pub(in crate::engine) fn nominal_frame_duration_ns(session: &LiveSession) -> i64 {
    duration_ns(session.configured.stream.frame_rate.frame_duration())
}

fn duration_ns(duration: FrameDuration) -> i64 {
    i64::try_from(duration.as_duration().as_nanos()).unwrap_or(i64::MAX)
}

impl CameraEngine {
    /// Бэкенд принял повторяющийся запрос основной сессии: журнал запоминает снимок и пишет `ae_request` (E24).
    pub(in crate::engine) fn journal_request_accepted(
        &mut self,
        ticket: RequestTicket,
        request: RepeatingRequest,
        planned: &PlannedRequest,
        generation: SessionGeneration,
        frame_duration: FrameDuration,
    ) {
        let last_result = self.three_a.last_seen_result().and_then(|result| {
            // Якорь нужен целиком: без метки сенсора задержку «запрос → кадр» не посчитать.
            Some(LastResultAnchor {
                frame_number: result.frame_number.0,
                sensor_ns: result.sensor_timestamp?.as_nanos(),
            })
        });
        let submission = RequestSubmission {
            ticket,
            request,
            plan: PlanFacts::of(planned),
            context: SubmissionContext {
                last_result,
                stream_generation: generation.0,
                frame_duration_ns: duration_ns(frame_duration),
            },
        };
        self.journal.ae_request_accepted(RequestLine::Primary, submission);
    }

    /// Пришёл результат кадра основной сессии: журнал повторяет состояния, которые положено повторить (FR36), и
    /// сверяет вид фокуса. Журнал только наблюдает: возвращать нечего.
    pub(in crate::engine) fn journal_on_result_frame(&mut self) {
        // Входы человека нового файла повторяются на первой же возможности, слои для них не нужны (E136).
        self.journal_repeat_inputs_if_owed();
        if self.journal.is_exposure_layer_active() {
            let standing = self.standing_request_tickets();
            self.journal.repeat_ae_requests_if_owed(standing);
        }
        self.white.repeat_state_if_owed();
        self.note_focus_state();
    }

    /// Номера запросов, которые движок держит сейчас на всех линиях: основной, тёплых и вторичной.
    fn standing_request_tickets(&self) -> StandingTickets {
        let mut standing = StandingTickets::NONE.with(
            RequestLine::Primary,
            self.standing_primary_request().map(|standing| standing.ticket),
        );
        for index in 0..crate::standby_config::StandbyConfig::MAX_CAMERAS {
            // Индекс меньше восьми: в `u8` помещается.
            let slot = StandbySlotId::new(u8::try_from(index).unwrap_or(u8::MAX));
            standing = standing.with(RequestLine::Standby(slot), self.standing_standby_ticket(slot));
        }
        standing.with(RequestLine::Secondary, self.dual_cam.standing_ticket())
    }

    /// Сверить вид фокуса с последним записанным (смена плана, скан, итог тапа) и при нужде повторить его (FR36).
    /// Слой выключен — вид даже не собирается (E13).
    pub(in crate::engine) fn note_focus_state(&mut self) {
        if !self.journal.is_focus_layer_active() {
            self.journal.forget_focus_state();
            return;
        }
        if let Some(view) = self.focus_view() {
            self.journal.focus_state_observed(view);
        }
    }

    /// Состояние фокуса для журнала: план из запроса в силе и прогресс из исполнителя фокуса. `None` — запроса нет
    /// (поток не идёт) или план «один выстрел» без номера тапа (недостижимо: такой план строится только из точки).
    fn focus_view(&self) -> Option<FocusView> {
        let request = self.session.as_ref()?.repeating?;
        let progress = self.three_a.focus_progress();
        let plan = match request.controls.focus {
            FocusPlan::FixedLens => FocusPlanRecord::FixedLens,
            FocusPlan::Continuous { .. } => FocusPlanRecord::Continuous,
            FocusPlan::SingleShot { .. } => FocusPlanRecord::SingleShot {
                request: self.tap_request_number(progress)?,
            },
            FocusPlan::Manual { distance } => FocusPlanRecord::Manual {
                distance_diopters: distance.diopters(),
            },
        };
        Some(FocusView {
            plan,
            capture_intent: translate::stream_intent(request.intent),
            progress: match progress {
                FocusProgress::FixedLens => FocusProgressRecord::FixedLens,
                FocusProgress::Manual => FocusProgressRecord::Manual,
                FocusProgress::Continuous { af_state } => FocusProgressRecord::Continuous {
                    af_state: af_state.map(translate::af_state),
                },
                FocusProgress::Scanning { request } => FocusProgressRecord::Scanning { request: request.0 },
                FocusProgress::Settled { request, outcome } => FocusProgressRecord::Settled {
                    request: request.0,
                    outcome: translate::focus_outcome(outcome),
                },
            },
        })
    }

    /// Номер тапа, чей однократный фокус стоит в запросе: из точки намерения, а если точки уже нет — из прогресса.
    fn tap_request_number(&self, progress: FocusProgress) -> Option<u64> {
        match self.desired.three_a.point {
            PointOfInterest::Point { request, .. } => Some(request.0),
            PointOfInterest::WholeFrame => match progress {
                FocusProgress::Scanning { request } | FocusProgress::Settled { request, .. } => Some(request.0),
                FocusProgress::FixedLens | FocusProgress::Manual | FocusProgress::Continuous { .. } => None,
            },
        }
    }
}
