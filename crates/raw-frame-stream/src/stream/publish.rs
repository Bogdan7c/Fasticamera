//! Раздача готового кадра потребителям: ячейка видоискателя (политика — `viewfinder_cell`), кольцо, очереди «ни одного молча».

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};

use super::state::HubState;
use super::state::PendingFrame;
use crate::counters::StreamAccounting;
use crate::lease::{RawFrameLease, SharedFrame};
use crate::producer_frame::ProducerFrame;

use super::deferred::Deferred;

impl HubState {
    /// Превращает ожидающий кадр в лизинг с паспортом и раздаёт его доли потребителям.
    ///
    /// Исходный лизинг — временный держатель хаба: он отпускается последним, поэтому буфер
    /// не уйдёт камере, пока хаб раздаёт доли, и уйдёт сразу, если никто долю не взял.
    pub(super) fn publish(&mut self, pending: PendingFrame, capture: FrameCaptureMeta, deferred: &mut Deferred) {
        let (Some(stream), Some(reader_pool)) = (self.passport.clone(), self.reader_pool) else {
            // Недостижимо (активный поток всегда с паспортом и пулом), но кадр не теряем.
            deferred.return_untouched_later(pending.frame);
            return;
        };
        let passport = RawFramePassport {
            stream,
            sequence: pending.sequence,
            sensor_timestamp: pending.sensor_timestamp,
            capture,
        };
        // Журнал: под замком только запоминаем готовые значения, отдаст их `StreamHub::with_state` после замка.
        deferred
            .journal_mut()
            .note_frame_published(&passport, pending.camera_loss_before);
        let frame: Box<dyn ProducerFrame> = pending.frame;
        let lease = SharedFrame::lease(
            passport,
            frame,
            pending.acquire_fence,
            pending.camera_loss_before,
            reader_pool,
            pending.arrived_at,
            self.accounting.clone(),
        );
        StreamAccounting::bump(&self.accounting.frames_published);

        self.give_to_viewfinder(&lease, deferred);
        self.give_to_ring(&lease, deferred);
        self.give_to_lossless_queues(&lease, deferred);
        deferred.release_unused_later(lease);
    }

    /// Доля видоискателю: что с ней делать, решает ячейка по действующей политике.
    fn give_to_viewfinder(&mut self, lease: &RawFrameLease, deferred: &mut Deferred) {
        self.viewfinder.accept(lease.share(), &self.accounting, deferred);
    }

    /// `KeepLast(N)`: кольцо хранится по возрастанию `sequence`; переполнение выбрасывает старейший.
    fn give_to_ring(&mut self, lease: &RawFrameLease, deferred: &mut Deferred) {
        if self.ring_capacity == 0 {
            return;
        }
        let incoming = lease.share();
        let incoming_sequence = incoming.passport().sequence;
        let position = self
            .ring
            .iter()
            .rposition(|held| held.passport().sequence < incoming_sequence)
            .map_or(0, |index| index + 1);
        self.ring.insert(position, incoming);
        while self.ring.len() > self.ring_capacity {
            let Some(oldest) = self.ring.pop_front() else { break };
            StreamAccounting::bump(&self.accounting.ring_evicted);
            deferred.release_unused_later(oldest);
        }
    }

    /// `NeverDropSilently`: кадр либо в очереди, либо брак с событием — тихо не теряется.
    /// Очереди с выключенным приёмом кадр не получают (решает `LosslessQueues`).
    fn give_to_lossless_queues(&mut self, lease: &RawFrameLease, deferred: &mut Deferred) {
        self.lossless.offer(lease, &self.accounting, deferred);
    }
}
