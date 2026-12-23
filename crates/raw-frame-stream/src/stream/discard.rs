//! Как поток называет в журнале кадры, которые очередь видоискателя выбросила, а рендер не забрал (sim-04d).
//!
//! Очередь видоискателя владеет такими кадрами и решает, когда они уходят; здесь только словарь: какая причина
//! прерывания потока какой причиной выброса называется. Само событие `frame_discarded` собирает
//! [`DeferredJournal`](super::journal::DeferredJournal) под замком хаба и отдаёт приёмнику после него — как
//! `camera_frame`.
//!
//! # Что называется, а что нет
//! * Называется кадр, который лежал в очереди видоискателя и ушёл из неё, не доехав до рендера: сброс очереди при
//!   конце потока, начале потока поверх идущего, обмене с тёплой камерой и опоздавшая публикация видеопути
//!   (`EveryFrame`). У такого кадра `camera_frame` уже записан: очередь получает его только после публикации.
//! * Не называется кадр, ждущий пары с ответом камеры: записи `camera_frame` у него ещё нет.
//! * Выбросом не называется обычная работа фото-видоискателя: замещение старого кадра новым (`LatestWins`),
//!   опоздавшая публикация при `LatestWins` и буфере с запасом, переполнение этого буфера. Это намеренный пропуск —
//!   отдельное событие `frame_skipped` (sim-11).
//! * Не называется переполнение очереди `EveryFrame`: о нём рендеру сообщает `take_queue_state` (потеря
//!   `queue_overflow` пишется рендером).
//! * Кадр в кольце снимков и в очередях «ни одного молча» отдельно не называется: это те же кадры, их судьбу
//!   решает очередь видоискателя, а кольцо и очереди потребителей имеют свои счётчики.

use frame_journal::record::FrameDiscardCause;

use super::lossless::StreamInterruptionCause;

/// Причина выброса, под которой журнал называет кадры очереди при сбросе из-за прерывания потока.
///
/// Начало потока поверх идущего (`StreamRestarted`) называется так же, как конец потока: для кадра очереди разницы
/// нет, поток кончился и этот кадр уже не доедет.
pub(super) fn discard_cause_of(interruption: StreamInterruptionCause) -> FrameDiscardCause {
    match interruption {
        StreamInterruptionCause::StreamRestarted | StreamInterruptionCause::StreamEnded => {
            FrameDiscardCause::StreamEnded
        }
        StreamInterruptionCause::StandbyPromoted => FrameDiscardCause::StreamExchanged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_is_named_exchanged_and_both_stream_endings_are_named_ended() {
        assert_eq!(
            discard_cause_of(StreamInterruptionCause::StandbyPromoted),
            FrameDiscardCause::StreamExchanged
        );
        for ending in [
            StreamInterruptionCause::StreamEnded,
            StreamInterruptionCause::StreamRestarted,
        ] {
            assert_eq!(discard_cause_of(ending), FrameDiscardCause::StreamEnded);
        }
    }
}
