//! Нумерация повторяющихся запросов (FR40): кто выдаёт номера и где движок помнит, какой номер «в силе».
//!
//! # Кто чем владеет
//! * [`RequestTicketIssuer`] — единственный счётчик движка: монотонный с 1, один на жизнь движка и на все
//!   пути повторяющихся запросов (основной, тёплые камеры, вторичная камера `Dual-Cam`);
//! * [`LiveSession`] помнит рядом с запросом номер последнего **принятого бэкендом** запроса сессии.
//!
//! # Инварианты
//! 1. Номер выдаётся только когда запрос действительно собираются отправлять: после сравнения «нужен ли
//!    новый запрос» (одинаковый план номер не тратит) и после сброса конвейера, прямо перед вызовом бэкенда.
//! 2. Номер **не входит** в [`RepeatingRequest`]/`RequestControls`: их сравнивают, и номер заставлял бы
//!    движок перезапускать запрос каждый раз (шторм перезапусков).
//! 3. Номер расходуется на попытку отправки, даже неудачную; «в силе» он становится только после `Ok`
//!    бэкенда (E24: журнал пишет факты, а не намерения). Неудачная отправка не трогает прежний номер в силе.
//! 4. Номер живёт и умирает вместе с запросом: запрос снят (`stop`, сброс конвейера, повышение тёплой) —
//!    номер в силе снят тоже. Сессия меняет роль целиком (`mem::swap` при повышении), поэтому номер едет
//!    вместе с ней, как ехала бы таблица происхождений бэкенда.

use camera_contract::request_ticket::RequestTicket;

use super::{CameraEngine, LiveSession, RepeatingRequest};
use crate::backend::SessionGeneration;
use camera_contract::stream::ConfiguredStream;

/// Счётчик номеров повторяющихся запросов движка.
#[derive(Debug, Clone, Copy)]
pub(super) struct RequestTicketIssuer {
    next: RequestTicket,
}

impl RequestTicketIssuer {
    /// Счётчик, который первым выдаст [`RequestTicket::FIRST`].
    pub(super) const fn new() -> Self {
        Self {
            next: RequestTicket::FIRST,
        }
    }

    /// Выдать следующий номер. Каждый вызов расходует номер — даже если отправка затем не удалась.
    pub(super) fn issue(&mut self) -> RequestTicket {
        let issued = self.next;
        self.next = issued.next();
        issued
    }
}

/// Повторяющийся запрос, который бэкенд принял и который сейчас в силе, вместе с его номером.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct StandingRequest {
    pub(super) ticket: RequestTicket,
    pub(super) request: RepeatingRequest,
}

impl LiveSession {
    /// Сессия без запроса: номера в силе нет.
    pub(super) fn new(generation: SessionGeneration, configured: ConfiguredStream) -> Self {
        Self {
            generation,
            configured,
            repeating: None,
            standing_ticket: None,
            slow_pipeline: super::slow_pipeline::SlowShutterPipeline::default(),
        }
    }

    /// Бэкенд принял повторяющийся запрос под этим номером: он в силе вместе с номером.
    pub(super) fn accept_repeating(&mut self, request: RepeatingRequest, ticket: RequestTicket) {
        self.repeating = Some(request);
        self.standing_ticket = Some(ticket);
    }

    /// Бэкенд принял запрос тёплой камеры: сам запрос тёплой хранит `Slot::issued`, здесь — только номер.
    pub(super) fn accept_standby_ticket(&mut self, ticket: RequestTicket) {
        self.standing_ticket = Some(ticket);
    }

    /// Запрос больше не идёт (остановлен, сброшен конвейер, роль сессии сменилась): номер снимается вместе с ним.
    pub(super) fn clear_repeating(&mut self) {
        self.repeating = None;
        self.standing_ticket = None;
    }

    /// Номер запроса, который бэкенд принял последним и который не снят.
    pub(super) fn standing_ticket(&self) -> Option<RequestTicket> {
        self.standing_ticket
    }

    /// Запрос в силе с его номером; `None`, если запроса нет.
    pub(super) fn standing_request(&self) -> Option<StandingRequest> {
        Some(StandingRequest {
            ticket: self.standing_ticket?,
            request: self.repeating?,
        })
    }
}

impl CameraEngine {
    /// Основной повторяющийся запрос, принятый бэкендом, и его номер. Для журнала: связь «кадр → запрос».
    pub(super) fn standing_primary_request(&self) -> Option<StandingRequest> {
        self.session.as_ref()?.standing_request()
    }

    /// Номер, под которым тёплая камера `slot` получила свой запрос в силе (`None`, если запроса нет).
    #[cfg_attr(not(test), allow(dead_code, reason = "читает журнал запросов (FR 05, пакет P5)"))]
    pub(super) fn standing_standby_ticket(&self, slot: crate::backend_standby::StandbySlotId) -> Option<RequestTicket> {
        self.standby.standing_ticket(slot)
    }
}
