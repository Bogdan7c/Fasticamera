//! Смена потока кадров внутри сессии: новый паспорт, пауза записи, ожидание приложения и отказ.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use camera_contract::frame_passport::StreamPassport;
use camera_contract::ids::CameraId;
use camera_core::backend::{BackendEvent, DeviceErrorKind};
use camera_source::NoticeKind;
use raw_frame_stream::{RawFrameProducer, StandbyBegin, StreamEpoch};
use shell_contract::time_source::TimeSource;

use super::director::Position;
use super::feeder::{Feeder, IDLE_WAIT, Live};
use super::pool::FramePool;
use super::session::{FeedSource, SessionError};
use super::stage::Stage;
use super::transport::lock_director;
use crate::journal::{StreamRole, StreamStartCause};
use crate::material::MaterialGap;
use crate::timeline::LegKind;

impl Feeder {
    /// Перед кадром запись сцены стояла на паузе, и об этом ещё не сказано: память алгоритмов через паузу не
    /// переносится, поэтому с кадра начинается новый поток.
    pub(super) fn paused_before(&self, position: Position) -> bool {
        if self.reported_gaps == Some((position.generation, position.index)) {
            return false;
        }
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        playlist.shots.get(position.index).is_some_and(|shot| {
            shot.gaps_before
                .iter()
                .any(|gap| matches!(gap, MaterialGap::Paused { .. }))
        })
    }

    pub(super) fn report_paused(&mut self, position: Position) {
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        if let Some(shot) = playlist.shots.get(position.index) {
            self.report_gaps(position, shot);
        }
    }

    /// Забрало ли приложение всё из видоискателя. Конец потока сбрасывает очередь: без ожидания последние кадры
    /// витка или отрезка не дошли бы до экрана. Не забирает дольше `stall_restart` — поток всё равно начнётся.
    pub(super) fn drained(&mut self) -> bool {
        let Some(room) = self.producer.viewfinder_room(self.epoch()) else {
            return true;
        };
        if room.occupied == 0 {
            return true;
        }
        let now = self.stage.time.instant();
        let since = *self.blocked_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= self.stage.config.stall_restart {
            return true;
        }
        self.pause(self.stage.config.wait_step);
        false
    }

    /// Новый поток кадров той же сессии: конец прежнего и начало с новым паспортом.
    pub(super) fn restart_stream(&mut self, position: Position, cause: StreamStartCause) {
        let previous = self.live;
        self.note_work();
        if self.down.is_none() {
            self.producer.end_stream(self.epoch());
            self.report_stream_ended(self.epoch());
        }
        let pool = self.pool.clone();
        let opened = open_stream(
            &self.stage,
            &self.producer,
            &self.source,
            &self.camera,
            self.role,
            position.run,
            Some(pool),
        );
        let (epoch, pool) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.down = Some(cause);
                self.restart_failed(&error);
                return;
            }
        };
        self.down = None;
        if self.restart_failures > 0 {
            self.restart_failures = 0;
            self.stage.notices.clear("stream.restart");
        }
        if cause == StreamStartCause::Restarted && self.role == StreamRole::Primary {
            // Новый виток начинается сравнимым: дыры и промахи прежнего к нему не относятся.
            for key in ["recorder_lost", "scene.read", "pace.stall"] {
                self.stage.notices.clear(key);
            }
        }
        if pool.layout() != self.pool.layout() {
            self.drop_ahead(0);
        }
        self.pool = pool;
        self.epoch.store(epoch.0, Ordering::Release);
        self.live = Live {
            run: position.run,
            generation: position.generation,
            // Смена отрезка внутри сцены память не сбрасывает: набиралась она с того же начала.
            began_at: match cause {
                StreamStartCause::SceneSegment => previous.began_at,
                _ => position.index,
            },
        };
        self.blocked_since = None;
        self.keep_time_across(cause, position);
        self.report_stream_began(epoch, cause);
        self.check_scene_camera();
    }

    /// Новый поток не начался: пометка и повтор, а после `restart_attempts` неудач — отказ устройства движку.
    fn restart_failed(&mut self, error: &SessionError) {
        self.restart_failures += 1;
        let attempts = self.stage.config.restart_attempts.max(1);
        let failed = self.restart_failures >= attempts;
        let outcome = if failed {
            "камера остановлена"
        } else {
            "пробую ещё раз"
        };
        self.stage.notices.raise(
            "stream.restart",
            NoticeKind::Unavailable,
            format!(
                "новый поток кадров не начат (попытка {} из {attempts}): {error}; {outcome}",
                self.restart_failures
            ),
        );
        if !failed {
            self.pause(IDLE_WAIT);
            return;
        }
        self.failed = true;
        if let Some(leg) = self.anchor.take()
            && self.role == StreamRole::Primary
        {
            self.stage.timeline.end_leg(leg.id, self.stage.time.boottime_ns());
        }
        self.stage.events.deliver(BackendEvent::DeviceError {
            device: self.device,
            error: DeviceErrorKind::CameraDevice,
        });
    }

    /// Смена отрезка сцены сохраняет сдвиг времени (пауза смены камеры остаётся); остальное начинает время заново.
    fn keep_time_across(&mut self, cause: StreamStartCause, position: Position) {
        let previous = self.anchor.take();
        if cause != StreamStartCause::SceneSegment {
            // Отсчёт начинается заново: набранное отставание прежнему потоку и осталось.
            self.last_pc_ns = None;
            self.forget_lag();
            return;
        }
        // Шаг со стоп-кадра на другой отрезок съёмки: продолжение считает первый кадр нового отрезка.
        if previous
            .as_ref()
            .is_some_and(|leg| matches!(leg.kind, LegKind::Still { .. }))
        {
            self.anchor = previous;
            return;
        }
        if self.role != StreamRole::Primary {
            return;
        }
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        let (Some(previous), Some(shot)) = (previous, playlist.shots.get(position.index)) else {
            return;
        };
        self.anchor = Some(self.stage.timeline.begin_leg(
            self.source.scene(),
            shot.scene_ns,
            previous.to_pc(shot.scene_ns),
        ));
    }
}

/// Начинает эпоху потока кадров с паспортом отрезка `run` и даёт пул под его кадры (прежний, если подходит).
pub(super) fn open_stream(
    stage: &Stage,
    producer: &RawFrameProducer,
    source: &FeedSource,
    camera: &CameraId,
    role: StreamRole,
    run: usize,
    previous_pool: Option<FramePool>,
) -> Result<(StreamEpoch, FramePool), SessionError> {
    let scene_run = source.run(run).ok_or(SessionError::NoFrames)?;
    let layout = scene_run.frames().next().ok_or(SessionError::NoFrames)?.layout;
    // Камера паспорта — та, что открыл движок; остальное — как записано.
    let passport = Arc::new(StreamPassport {
        camera: camera.clone(),
        ..StreamPassport::clone(&scene_run.passport)
    });
    let start = match role {
        StreamRole::Standby => match producer.begin_standby_stream(passport) {
            StandbyBegin::Started(start) => start,
            StandbyBegin::LimitReached { limit } => return Err(SessionError::StandbyLimit { limit }),
        },
        StreamRole::Primary | StreamRole::Secondary => producer.begin_stream(passport),
    };
    let size = usize::try_from(start.pool.reader_max_images()).unwrap_or(usize::MAX)
        + stage.config.read_ahead_frames
        + stage.config.spare_buffers;
    let pool = match previous_pool.filter(|pool| pool.layout() == layout && pool.size() >= size) {
        Some(pool) => pool,
        None => match FramePool::allocate(stage.memory.as_ref(), layout, size) {
            Ok(pool) => pool,
            Err(error) => {
                if role == StreamRole::Standby {
                    producer.end_standby_stream(start.epoch);
                } else {
                    producer.end_stream(start.epoch);
                }
                return Err(error.into());
            }
        },
    };
    Ok((start.epoch, pool))
}
