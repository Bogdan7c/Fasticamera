//! Подача под пошаговым водителем (`sim-10`): порядок вызовов тот же, что в живом режиме, но кадр уходит по заказу, а не
//! по сроку.
//!
//! Ход потока подачи: дождаться возврата буферов → приготовить следующий кадр (дочитать его с диска) → назвать водителю
//! срок → исполнить заказ, если он есть. Всё, что зависит от служебных потоков (чтение, возврат по fence), поток
//! дожидается по-настоящему внутри своего хода: тогда итог не зависит от скорости диска и видеокарты.

use std::sync::Arc;

use camera_contract::capture_result::SensorTimestamp;
use camera_source::{MaterialFrame, NoticeKind, OrderOutcome};
use shell_contract::clock::BoottimeNanos;

use super::director::{Position, Take};
use super::feeder::{Delivery, Feeder, HOLD_WAIT, duration_ns};
use super::feeder_steps::ExactStep;
use super::stepping::{DueFrame, Offer};
use super::transport::lock_director;
use crate::journal::StreamRole;
use crate::phone_tempo::PhoneQueue;

impl Feeder {
    /// Управляет ли темпом водитель.
    pub(super) fn is_stepped(&self) -> bool {
        self.stage.transport.stepping().is_taken()
    }

    /// Начало хода: буферы, чья работа кончилась, уже в пуле; прошлое предложение снято.
    pub(super) fn open_step(&mut self) {
        if !self.stage.reaper.wait_idle(self.stage.config.stepped_wait_limit) {
            self.stage.notices.raise(
                "stepped.buffers",
                NoticeKind::NotComparable,
                "fence кадров не дождались: этот прогон может отличаться от других",
            );
        }
        self.stage.transport.stepping().offer(self.lane, Offer::Nothing);
    }

    /// Конец хода: заказ, до исполнения которого дело не дошло (камеру остановили, поток меняется), потерян.
    pub(super) fn close_step(&self) {
        self.stage
            .transport
            .stepping()
            .settle_order(self.lane, OrderOutcome::Lost);
    }

    /// Кадров этой камеры больше не будет. Отрезок времени не кончается: вторая камера ещё может доигрывать пару
    /// последнего кадра.
    pub(super) fn offer_finished(&mut self) {
        self.stage
            .transport
            .stepping()
            .offer(self.lane, Offer::Finished(self.role));
        if self.role == StreamRole::Primary {
            self.report_holding();
        }
        self.pause(HOLD_WAIT);
    }

    /// Готовит кадр позиции, называет водителю его срок и исполняет заказ.
    pub(super) fn feed_stepped(&mut self, position: Position) {
        self.prefetch(position);
        self.finish_read(position.index);
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        let Some((shot, index)) = playlist.shots.get(position.index).and_then(|shot| {
            let frame = self.source.frame(shot.run, shot.item)?;
            Some((shot, frame.index.0))
        }) else {
            self.pause(HOLD_WAIT);
            return;
        };
        let timing = self.timing_for(position, shot);
        self.note_leg(&timing.leg);
        let deadline = timing.pc_ns + duration_ns(self.stage.config.delivery_delay);
        let frame = MaterialFrame {
            index,
            scene_ns: shot.scene_ns,
        };
        let stepping = self.stage.transport.stepping();
        // Темп телефона касается только нового кадра материала: повтор стоп-кадра телефон не снимал.
        let phone = stepping.phone().filter(|_| position.take == Take::Advance);
        let queue = phone.as_ref().map_or(PhoneQueue::Kept, |_| shot.phone_queue);
        stepping.offer(
            self.lane,
            Offer::Due(DueFrame {
                role: self.role,
                at_ns: deadline,
                frame,
                position,
                scene: self.source.scene(),
                shift_ns: timing.pc_ns - shot.scene_ns,
                queue,
            }),
        );
        if stepping.ordered(self.lane) != Some(position) {
            self.pause(HOLD_WAIT);
            return;
        }
        let queue_is_full = self
            .producer
            .viewfinder_room(self.epoch())
            .is_some_and(|room| room.free == 0);
        let read = self
            .ahead
            .front()
            .is_some_and(|ahead| ahead.index == position.index && ahead.ready.is_some());
        // Нет буфера под кадр (все у приложения) или некуда положить: кадр остаётся следующим, а долгое «некуда»
        // по часам водителя начинает поток заново — как в живом режиме.
        if queue_is_full || !read {
            stepping.settle_order(self.lane, OrderOutcome::NoRoom);
            self.blocked(position);
            return;
        }
        self.blocked_since = None;
        let Some(outcome) = self.ahead.pop_front().and_then(|ahead| ahead.ready) else {
            return;
        };
        if position.take == Take::Advance {
            self.report_gaps(position, shot);
        }
        if queue == PhoneQueue::Overflowed {
            self.producer
                .expect_viewfinder_overflow(self.epoch(), SensorTimestamp::from_nanos(timing.pc_ns));
        }
        let result = match outcome {
            Ok(ready) => match self.deliver(position, ExactStep::ClockRuns, shot, ready, &timing, deadline) {
                Delivery::Delivered { number } => {
                    if let Some(phone) = phone.filter(|_| queue == PhoneQueue::Overflowed) {
                        phone.note_dropped();
                    }
                    OrderOutcome::Delivered {
                        frame,
                        camera: self.camera.clone(),
                        timestamp: BoottimeNanos::from_nanos(timing.pc_ns),
                        frame_number: number,
                    }
                }
                Delivery::NotTaken => OrderOutcome::Lost,
            },
            Err(failure) => {
                self.note_work();
                self.skip_unreadable(position, shot, &timing, &failure);
                OrderOutcome::Unreadable
            }
        };
        self.stage.transport.stepping().settle_order(self.lane, result);
    }

    /// Дочитывает первый кадр очереди, если это кадр `index`: медленный диск задерживает ход, но не меняет его итог.
    fn finish_read(&mut self, index: usize) {
        if let Some(front) = self.ahead.front_mut()
            && front.index == index
            && front.ready.is_none()
        {
            front.ready = Some(front.outcome.wait());
        }
    }

    /// Бросает прочитанное и читаемое вперёд, начиная с `keep`-го кадра очереди. Под водителем недочитанное сначала
    /// дочитывается: иначе буфер вернулся бы в пул из потока чтения когда придётся.
    pub(super) fn drop_ahead(&mut self, keep: usize) {
        if self.is_stepped() {
            for ahead in self.ahead.iter_mut().skip(keep) {
                if ahead.ready.is_none() {
                    ahead.ready = Some(ahead.outcome.wait());
                }
            }
        }
        self.ahead.truncate(keep);
    }
}
