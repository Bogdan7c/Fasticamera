//! Белая повтора записанной сцены на ПК (sim-11): что из указаний владельца белой рендер видит на кадре.
//!
//! Движок порта спрашивает источник заранее, а рендер получает вопрос ровно на том кадре, на котором телефон дал
//! ответ, и указание из ответа — ровно на том кадре, на котором телефон его увидел. Остальное (рука, шкала, смены без
//! ответа) проходит без задержки. О записи телефона рендер не знает: кадры называет порт расписания
//! [`WhiteExchangeSchedule`].
//!
//! В сборке телефона этого модуля нет.
//!
//! [`WhiteExchangeSchedule`]: shell_contract::white_schedule::WhiteExchangeSchedule

use camera_contract::three_a::{DirectiveGeneration, DirectiveSlot};
use camera_contract::white::{WhiteDirective, WhiteRequestId, WhiteSourceRequest};
use shell_contract::white_schedule::{SharedWhiteExchangeSchedule, WhiteExchangeTurn};

/// Придерживает указания и вопросы до кадров телефона.
pub(super) struct ReplayGate {
    schedule: SharedWhiteExchangeSchedule,
    /// Последнее указание из ящика: владелец белой о повторе не знает.
    latest: Option<(DirectiveGeneration, WhiteDirective)>,
    /// Что рендер видит сейчас.
    shown: Option<WhiteDirective>,
    /// Записанный обмен подготавливаемого кадра.
    turn: Option<WhiteExchangeTurn>,
    /// Заявка, уже показанная рендеру.
    revealed: Option<WhiteRequestId>,
    /// Заявка движка, ждущая своего кадра.
    hidden: Option<WhiteRequestId>,
    /// Ответ, указание из которого ждёт своего кадра.
    awaiting: Option<(WhiteRequestId, WhiteExchangeTurn)>,
}

impl ReplayGate {
    pub(super) fn new(schedule: SharedWhiteExchangeSchedule) -> Self {
        Self {
            schedule,
            latest: None,
            shown: None,
            turn: None,
            revealed: None,
            hidden: None,
            awaiting: None,
        }
    }

    /// Указание, каким рендер видит его на кадре `frame_sensor_ns`; `None` — указаний ещё не было. Зовётся один раз
    /// на каждый подготавливаемый кадр.
    pub(super) fn view(
        &mut self,
        frame_sensor_ns: i64,
        directives: &DirectiveSlot<WhiteDirective>,
    ) -> Option<(DirectiveGeneration, WhiteDirective)> {
        if let Some(newer) = directives.newer_than(self.latest.map(|(generation, _)| generation)) {
            self.latest = Some(newer);
        }
        self.turn = self.schedule.exchange_answered_on(frame_sensor_ns);
        let (generation, newest) = self.latest?;
        let request = self.reveal(newest.request);
        let white = self.due_white(frame_sensor_ns, newest);
        let visible = WhiteDirective { request, ..white };
        self.shown = Some(visible);
        Some((generation, visible))
    }

    /// Источник прогона ответил на заявку на кадре последнего [`Self::view`].
    pub(super) fn note_answered(&mut self, request: WhiteRequestId) {
        // Ответ позже своего кадра (источник не был готов) расписание уже посчитает пропущенным.
        if let Some(turn) = self.turn
            && self.revealed == Some(request)
        {
            self.schedule.note_answered(turn.answered_on_sensor_ns);
            self.awaiting = Some((request, turn));
        }
    }

    /// Вопрос виден рендеру с записанного кадра и пока движок его не снял.
    fn reveal(&mut self, request: Option<WhiteSourceRequest>) -> Option<WhiteSourceRequest> {
        let id = request.map(|request| request.id);
        if self.hidden.is_some() && self.hidden != id {
            self.schedule.note_request_never_shown();
            self.hidden = None;
        }
        let request = request?;
        if self.turn.is_none() && self.revealed != Some(request.id) {
            self.hidden = Some(request.id);
            return None;
        }
        self.revealed = Some(request.id);
        self.hidden = None;
        Some(request)
    }

    /// Белая, положенная на этом кадре: из ещё не наставшего ответа — прежняя, иначе последняя.
    fn due_white(&mut self, frame_sensor_ns: i64, newest: WhiteDirective) -> WhiteDirective {
        let Some((request, turn)) = self.awaiting else {
            return newest;
        };
        if newest.from_answer != Some(request) {
            return newest;
        }
        if frame_sensor_ns < turn.seen_on_sensor_ns
            && let Some(shown) = self.shown
        {
            return shown;
        }
        self.schedule.note_seen(turn.answered_on_sensor_ns, frame_sensor_ns);
        self.awaiting = None;
        newest
    }
}

#[cfg(test)]
#[path = "replay_gate_tests.rs"]
mod tests;
