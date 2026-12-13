//! Повторяющийся запрос, как его хранит fake: параметры и номер (FR40) лежат в одном значении.
//!
//! Один `Option<FakeRepeating>` вместо пары `Option` значит, что номер снимается вместе с запросом
//! (остановка, закрытие сессии, обмен ролей тёплой) без отдельной синхронизации.

use camera_contract::control::CaptureIntent;
use camera_contract::request_ticket::RequestTicket;

use crate::request_controls::RequestControls;

/// Принятый fake-бэкендом повторяющийся запрос с номером, под которым его прислал движок.
#[derive(Debug, Clone, Copy)]
pub(super) struct FakeRepeating {
    pub(super) intent: CaptureIntent,
    pub(super) controls: RequestControls,
    pub(super) ticket: RequestTicket,
}

impl FakeRepeating {
    pub(super) fn new(intent: CaptureIntent, controls: &RequestControls, ticket: RequestTicket) -> Self {
        Self {
            intent,
            controls: *controls,
            ticket,
        }
    }

    /// Параметры запроса без номера — то, что отдают публичные аксессоры `*_repeating_request`.
    pub(super) fn parameters(self) -> (CaptureIntent, RequestControls) {
        (self.intent, self.controls)
    }
}
