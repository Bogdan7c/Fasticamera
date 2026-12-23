//! Обмен «вопрос о белой — ответ — указание» глазами рендера: на каком кадре он ответил источником и на каком увидел
//! указание из этого ответа. Только для записи `white_exchange` в журнале: ни одно решение отсюда не зависит.

use camera_contract::white::WhiteRequestId;
use frame_journal::record::{FrameKey, WhiteExchangeRecord};

/// Ответ, ждущий своего указания.
#[derive(Debug, Default)]
pub(super) struct ExchangeWatch {
    awaiting: Option<(WhiteRequestId, FrameKey)>,
}

impl ExchangeWatch {
    /// Подготовлен кадр `frame`: `from_answer` — из какого ответа действующее указание, `answered` — на какую заявку
    /// источник ответил на этом кадре. Возвращает обмен, замкнувшийся на этом кадре.
    pub(super) fn observe(
        &mut self,
        frame: FrameKey,
        from_answer: Option<WhiteRequestId>,
        answered: Option<WhiteRequestId>,
    ) -> Option<WhiteExchangeRecord> {
        // Сначала прежний ответ: на одном кадре могут прийти указание из него и новый вопрос.
        let closed = self
            .awaiting
            .filter(|&(request, _)| from_answer == Some(request))
            .map(|(_, answered_on)| {
                self.awaiting = None;
                WhiteExchangeRecord {
                    answered_on,
                    seen_on: frame,
                }
            });
        if let Some(request) = answered {
            self.awaiting = Some((request, frame));
        }
        closed
    }

    /// Поток камеры сменился: ждать нечего.
    pub(super) fn forget(&mut self) {
        self.awaiting = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u64) -> FrameKey {
        FrameKey {
            seq,
            sensor_ns: i64::try_from(seq).unwrap_or_default() * 10,
        }
    }

    fn request(id: u64) -> Option<WhiteRequestId> {
        Some(WhiteRequestId(id))
    }

    fn exchange(answered_on: u64, seen_on: u64) -> Option<WhiteExchangeRecord> {
        Some(WhiteExchangeRecord {
            answered_on: frame(answered_on),
            seen_on: frame(seen_on),
        })
    }

    #[test]
    fn the_answer_frame_is_joined_with_the_first_frame_that_sees_its_directive() {
        let mut watch = ExchangeWatch::default();
        assert_eq!(watch.observe(frame(1), None, request(7)), None);
        assert_eq!(watch.observe(frame(2), None, None), None, "указания из ответа ещё нет");
        assert_eq!(watch.observe(frame(4), request(7), None), exchange(1, 4));
        assert_eq!(
            watch.observe(frame(5), request(7), None),
            None,
            "один обмен — одна запись"
        );
    }

    #[test]
    fn a_new_answer_on_the_closing_frame_starts_the_next_exchange() {
        let mut watch = ExchangeWatch::default();
        let _ = watch.observe(frame(1), None, request(1));
        assert_eq!(watch.observe(frame(2), request(1), request(2)), exchange(1, 2));
        assert_eq!(watch.observe(frame(3), request(2), None), exchange(2, 3));
    }

    #[test]
    fn a_directive_that_is_not_from_the_answer_is_not_an_exchange() {
        let mut watch = ExchangeWatch::default();
        let _ = watch.observe(frame(1), None, request(3));
        // Рука сняла белую раньше, чем движок прочёл ответ: указание не из ответа.
        assert_eq!(watch.observe(frame(2), None, None), None);
        watch.forget();
        assert_eq!(
            watch.observe(frame(3), request(3), None),
            None,
            "после смены потока ждать нечего"
        );
    }
}
