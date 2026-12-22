//! Подача не-основных ролей: тёплая камера (один кадр «поток идёт») и вторая камера (за основной по времени).

use std::sync::Arc;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameCaptureDetails;
use camera_core::backend::BackendEvent;
use raw_frame_stream::OfferedFrame;
use scene_inputs::SceneStream;
use shell_contract::sync_fence::GpuWaitFence;
use shell_contract::time_source::TimeSource;

use super::feeder::{Feeder, HOLD_WAIT, IDLE_WAIT, Live, duration_ns, replayed_result};
use super::frame::ReplayFrame;
use super::transport::lock_director;
use crate::journal::StreamRole;
use crate::timeline::{Leg, LegKind};

impl Feeder {
    /// Обмен ролей: тёплая стала основной или наоборот; эпоха у сессии та же.
    pub(super) fn switch_role(&mut self, role: StreamRole) {
        self.forget_lag();
        self.forget_follower_due();
        self.note_work();
        self.role = role;
        self.drop_ahead(0);
        self.blocked_since = None;
        self.anchor = None;
        self.last_pc_ns = None;
        self.pace.reset();
        if role == StreamRole::Primary {
            // Позицию на отрезок своей камеры уже переставил бэкенд.
            let mut director = lock_director(&self.source.director);
            let position = director.peek();
            let began_at = position.map_or(0, |position| position.index);
            // Тёплую настраивали на отрезке, который был ближайшим тогда; обмен мог прийти на более позднем отрезке
            // той же камеры. Паспорт тот же — значит, поток тот же и начинать его заново незачем.
            let run = position
                .map(|position| position.run)
                .filter(|run| self.source.same_passport(self.live.run, *run))
                .unwrap_or(self.live.run);
            self.live = Live {
                run,
                generation: director.generation(),
                began_at,
            };
            drop(director);
            self.check_scene_camera();
        } else {
            self.announced = true;
        }
    }

    /// Вторая камера идёт за отрезком времени основной, если снята одновременно с ней, иначе своим.
    pub(super) fn feed_secondary(&mut self) {
        let primary = self
            .stage
            .timeline
            .current()
            .filter(|leg| leg.scene == self.source.scene() && self.source.stream == SceneStream::Secondary);
        if let Some(leg) = primary {
            if leg.pc_end_ns.is_some() {
                self.forget_follower_due();
                self.pause(HOLD_WAIT);
                return;
            }
            let shift_ns = leg.shift_ns();
            // Переставляется только под новый отсчёт основной: стоп-кадр и продолжение после него позицию не двигают.
            let new_count = leg.kind == LegKind::Running && self.followed_offset != Some(shift_ns);
            if self.followed_offset.is_none() || new_count {
                self.follow(&leg);
            }
            self.followed_offset = Some(shift_ns);
            let stands = self.stands_with_primary(&leg);
            lock_director(&self.source.director).set_follows_still(stands);
            self.anchor = Some(leg);
        } else if self.anchor.is_none() && self.stage.primary_frame_expected() {
            // Свой отсчёт времени начинается в фазе кадров основной: дождаться первого.
            self.pause(self.stage.config.wait_step);
            return;
        }
        self.feed_from_director();
    }

    /// Встаёт на кадр, соответствующий отрезку основной камеры.
    fn follow(&mut self, leg: &Leg) {
        let delay = duration_ns(self.stage.config.delivery_delay);
        let now_in_scene = leg.to_scene(self.stage.time.boottime_ns() - delay);
        let mut director = lock_director(&self.source.director);
        let index = director.playlist().first_at_or_after(now_in_scene);
        // Основная вернулась назад — у второй тоже новый виток (и новый поток).
        if index < director.next_index() {
            director.restart();
        }
        director.seek(index);
        drop(director);
        self.drop_ahead(0);
    }

    /// Тёплая камера: один кадр и ответ, чтобы движок узнал, что поток идёт. Байты никто не увидит — их не читаем.
    pub(super) fn feed_standby(&mut self) {
        if self.announced {
            self.pause(IDLE_WAIT);
            return;
        }
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        let Some(shot) = playlist.shots.get(self.live.began_at) else {
            return;
        };
        let (Some(frame), Some(buffer)) = (self.source.frame(shot.run, shot.item), self.pool.try_acquire()) else {
            self.pause(self.stage.config.wait_step);
            return;
        };
        let pc_ns = self.stage.time.boottime_ns();
        let epoch = self.epoch();
        self.producer.offer_frame(
            epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(pc_ns),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(ReplayFrame::new(buffer, self.stage.reaper.clone())),
            },
            self.stage.time.instant(),
        );
        if let (Some(result), Some(color)) = (replayed_result(frame, pc_ns, None), frame.color) {
            self.producer
                .offer_capture_result(epoch, FrameCaptureDetails { result, color }, self.stage.time.instant());
        }
        self.note_work();
        self.announced = true;
        self.stage.events.deliver(BackendEvent::StandbyStreaming {
            session: self.generation,
        });
    }
}
