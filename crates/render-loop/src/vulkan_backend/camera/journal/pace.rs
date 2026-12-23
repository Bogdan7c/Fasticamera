//! «Время железа» в журнале (sim-11): когда ответы видеокарты дошли до решений, что с ними стало и какие кадры
//! пропущены намеренно. Журнал только наблюдает: ни одно решение камеры от этих записей не зависит.

use frame_journal::record::{
    AnswerFateRecord, AnswersTakenRecord, BaseRecord, EventRecord, FrameKey, FrameSkipReason, WhiteExchangeRecord,
};

use super::super::frame_role::ViewfinderFrameRole;
use super::RenderJournal;

/// Причина намеренного пропуска кадра по его роли в видоискателе; `None` — кадр идёт на экран, пропуска нет.
pub(in crate::vulkan_backend::camera) fn skip_reason_of(role: ViewfinderFrameRole) -> Option<FrameSkipReason> {
    match role {
        ViewfinderFrameRole::Shown => None,
        ViewfinderFrameRole::Bracket => Some(FrameSkipReason::Bracket),
        ViewfinderFrameRole::FlashStill => Some(FrameSkipReason::FlashStill),
    }
}

impl RenderJournal {
    /// Ответы видеокарты кадра `source` дошли до решений начиная с кадра `taken_on`.
    pub(in crate::vulkan_backend::camera) fn answers_taken(&self, source: FrameKey, taken_on: FrameKey) {
        self.sink
            .emit_base(|| BaseRecord::AnswersTaken(AnswersTakenRecord { source, taken_on }));
    }

    /// Обмен о белой с движком камеры замкнулся на этом кадре.
    pub(in crate::vulkan_backend::camera) fn white_exchange(&self, exchange: WhiteExchangeRecord) {
        self.sink.emit_base(|| BaseRecord::WhiteExchange(exchange));
    }

    /// Что стало с ответами видеокарты одного слота.
    pub(in crate::vulkan_backend::camera) fn answer_fate(&self, fate: AnswerFateRecord) {
        self.sink.emit_base(|| BaseRecord::AnswerFate(fate));
    }

    /// Кадр пропущен намеренно: ни шага видео, ни показа у него не будет.
    pub(in crate::vulkan_backend::camera) fn frame_skipped(&self, frame: FrameKey, reason: FrameSkipReason) {
        self.sink.emit_base(|| {
            BaseRecord::Event(EventRecord::FrameSkipped {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
                reason,
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_frames_kept_off_the_screen_have_a_skip_reason() {
        assert_eq!(skip_reason_of(ViewfinderFrameRole::Shown), None);
        assert_eq!(
            skip_reason_of(ViewfinderFrameRole::Bracket),
            Some(FrameSkipReason::Bracket)
        );
        assert_eq!(
            skip_reason_of(ViewfinderFrameRole::FlashStill),
            Some(FrameSkipReason::FlashStill)
        );
    }
}
