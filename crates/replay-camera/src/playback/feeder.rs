//! Поток подачи одной сессии камеры: кадр сцены — в буфер, в темпе сцены, тем же порядком вызовов, что на телефоне.
//!
//! Порядок на кадр: `offer_frame` → `CaptureCompleted` движку → `offer_capture_result_with_full_result`. Подача не
//! обгоняет приложение: ждёт свободный буфер пула и место в очереди видоискателя; отставание копится, кадры не
//! теряются. Роль сессии (основная, тёплая, вторая) меняется приказом бэкенда.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::frame_passport::FrameCaptureDetails;
use camera_contract::ids::CameraId;
use camera_contract::three_a::RequestOrigin;
use camera_core::backend::{BackendEvent, DeviceGeneration, SessionGeneration};
use camera_source::NoticeKind;
use raw_frame_stream::{OfferOutcome, OfferedFrame, RawFrameProducer, StreamEpoch};
use shell_contract::sync_fence::GpuWaitFence;

use super::director::Position;
use super::feeder_streams::open_stream;
use super::frame::{ReplayFrame, full_result_handle};
use super::lag::LagWatch;
use super::pace::PaceMeter;
use super::playlist::Shot;
use super::pool::FramePool;
use super::reader::{PendingRead, ReadFailure, ReadOutcome, ReadyFrame};
use super::session::{Control, FeedSource, SessionError, SessionStart};
use super::stage::Stage;
use super::transport::lock_director;
use crate::journal::{FrameOutcome, StreamRole, StreamStartCause};
use crate::material::MaterialFrame;
use crate::services::boottime_now_ns;
use crate::timeline::{Leg, LegId, PlaybackTimeline};

/// Как долго спит поток без дела: любой приказ будит его раньше.
pub(super) const IDLE_WAIT: Duration = Duration::from_millis(50);
/// Как часто замерший материал проверяет, не велели ли идти снова (команды панели его не будят).
pub(super) const HOLD_WAIT: Duration = Duration::from_millis(5);
/// Самый долгий сон до срока кадра: чтобы смена позиции командой панели не ждала долго.
const DEADLINE_WAIT: Duration = Duration::from_millis(20);

/// Идущий поток кадров сессии.
#[derive(Debug, Clone, Copy)]
pub(super) struct Live {
    pub(super) run: usize,
    pub(super) generation: u64,
    /// Кадр списка, с которого поток начал набирать память алгоритмов (0 — с начала сцены).
    pub(super) began_at: usize,
}

/// Кадр, читаемый вперёд.
pub(super) struct Ahead {
    index: usize,
    outcome: PendingRead,
    /// Ответ, уже забранный из приёмника, но не поданный.
    ready: Option<ReadOutcome>,
}

pub(crate) struct Feeder {
    pub(super) stage: Arc<Stage>,
    pub(super) control: Arc<Control>,
    pub(super) source: Arc<FeedSource>,
    pub(super) camera: CameraId,
    pub(super) generation: SessionGeneration,
    pub(super) producer: RawFrameProducer,
    pub(super) epoch: Arc<AtomicU64>,
    pub(super) pool: FramePool,
    pub(super) role: StreamRole,
    pub(super) live: Live,
    /// Отрезок времени материала; `None` — начнётся с ближайшего кадра.
    pub(super) anchor: Option<Leg>,
    /// Свои отрезки второй камеры, играющей не в такт основной.
    own_timeline: PlaybackTimeline,
    /// Камера записи, которую играет эта камера.
    pub(super) source_camera: CameraId,
    pub(super) device: DeviceGeneration,
    /// Прежний поток кадров кончен, а новый начать не удалось: с этой причиной и повторить.
    pub(super) down: Option<StreamStartCause>,
    /// Неудачных перезапусков потока подряд.
    pub(super) restart_failures: u32,
    /// Камера объявлена сломанной: кадров больше не будет, движок переоткроет устройство.
    pub(super) failed: bool,
    /// Начало потока, ещё не записанное в журнал: ждёт отрезка времени первого кадра.
    pub(super) unreported_start: Option<(StreamEpoch, StreamStartCause)>,
    /// Отрезок времени, уже названный в журнале.
    pub(super) reported_leg: Option<(LegId, i64)>,
    /// Сдвиг времени основной камеры, за которым идёт вторая.
    pub(super) followed_offset: Option<i64>,
    pub(super) ahead: VecDeque<Ahead>,
    pub(super) pace: PaceMeter,
    pub(super) lag: LagWatch,
    pub(super) blocked_since: Option<Instant>,
    /// Событие «поток идёт» тёплой или второй камеры уже послано.
    pub(super) announced: bool,
    pub(super) seen_resumes: u64,
    /// Дыры, уже названные: поколение и кадр.
    pub(super) reported_gaps: Option<(u64, usize)>,
}

impl Feeder {
    /// Начинает первый поток сессии и выделяет пул (зовётся на потоке камеры, до запуска подачи).
    pub(super) fn open(stage: Arc<Stage>, control: Arc<Control>, start: &SessionStart) -> Result<Self, SessionError> {
        let playlist = Arc::clone(lock_director(&start.source.director).playlist());
        let shot = playlist.shots.get(start.index).ok_or(SessionError::NoFrames)?;
        let generation = lock_director(&start.source.director).generation();
        let (epoch, pool) = open_stream(
            &stage,
            &start.producer,
            &start.source,
            &start.camera,
            start.role,
            shot.run,
            None,
        )?;
        let mut feeder = Self {
            control,
            source: Arc::clone(&start.source),
            camera: start.camera.clone(),
            generation: start.generation,
            producer: start.producer.clone(),
            epoch: Arc::new(AtomicU64::new(epoch.0)),
            pool,
            role: start.role,
            live: Live {
                run: shot.run,
                generation,
                began_at: start.index,
            },
            anchor: None,
            own_timeline: PlaybackTimeline::default(),
            source_camera: start.source_camera.clone(),
            device: start.device,
            down: None,
            restart_failures: 0,
            failed: false,
            unreported_start: None,
            reported_leg: None,
            followed_offset: None,
            ahead: VecDeque::new(),
            pace: PaceMeter::default(),
            lag: LagWatch::default(),
            blocked_since: None,
            announced: false,
            seen_resumes: 0,
            reported_gaps: None,
            stage,
        };
        feeder.stage.notices.clear("stream.restart");
        feeder.check_scene_camera();
        feeder.report_stream_began(epoch, StreamStartCause::Configured);
        Ok(feeder)
    }

    pub(super) fn epoch_cell(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.epoch)
    }

    pub(super) fn epoch(&self) -> StreamEpoch {
        StreamEpoch(self.epoch.load(Ordering::Acquire))
    }

    pub(super) fn run(mut self) {
        while self.step() {}
        self.close();
    }

    /// Один шаг подачи; `false` — пора выходить.
    fn step(&mut self) -> bool {
        let orders = self.control.orders();
        if orders.stop {
            return false;
        }
        if self.failed {
            self.control.pause(IDLE_WAIT);
            return true;
        }
        if orders.role != self.role {
            self.switch_role(orders.role);
        }
        if !orders.requesting {
            // Датчики и звук идут по отрезку основной камеры: кадров нет — отрезок кончился.
            if let Some(leg) = self.anchor.take()
                && self.role == StreamRole::Primary
            {
                self.stage.timeline.end_leg(leg.id, boottime_now_ns());
            }
            self.blocked_since = None;
            self.forget_lag();
            self.control.pause(IDLE_WAIT);
            return true;
        }
        if orders.resumes != self.seen_resumes {
            // Запрос стоял: прошедшее время материалу не принадлежит.
            self.seen_resumes = orders.resumes;
            if self.role != StreamRole::Standby {
                self.anchor = None;
            }
            self.blocked_since = None;
            self.pace.reset();
            self.forget_lag();
        }
        match self.role {
            StreamRole::Standby => self.feed_standby(),
            StreamRole::Primary => self.feed_from_director(),
            StreamRole::Secondary => self.feed_secondary(),
        }
        true
    }

    /// Основная камера и вторая: что сейчас по позиции.
    pub(super) fn feed_from_director(&mut self) {
        let position = lock_director(&self.source.director).peek();
        let Some(position) = position else {
            self.hold();
            return;
        };
        if let Some(cause) = self.down {
            self.restart_stream(position, cause);
            return;
        }
        if position.run != self.live.run || position.generation != self.live.generation {
            let cause = if position.generation == self.live.generation {
                StreamStartCause::SceneSegment
            } else {
                StreamStartCause::Restarted
            };
            if self.drained() {
                self.restart_stream(position, cause);
            }
            return;
        }
        if position.index != self.live.began_at && self.paused_before(position) {
            if self.drained() {
                self.report_paused(position);
                self.restart_stream(position, StreamStartCause::RecordingResumed);
            }
            return;
        }
        self.feed(position);
    }

    /// Материал доиграл: последний кадр остаётся на экране.
    pub(super) fn hold(&mut self) {
        if self.role == StreamRole::Primary {
            self.report_holding();
            // Отрезок кончается один раз: повторные вызовы сдвигали бы его конец, и датчики шли бы дальше.
            if let Some(leg) = self.anchor.take() {
                self.stage.timeline.end_leg(leg.id, boottime_now_ns());
            }
        }
        self.ahead.clear();
        self.blocked_since = None;
        self.forget_lag();
        self.control.pause(HOLD_WAIT);
    }

    /// Готовит кадр позиции и подаёт его, когда пришло время и приложению есть куда его принять.
    fn feed(&mut self, position: Position) {
        self.prefetch(position);
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        let Some(shot) = playlist.shots.get(position.index) else {
            return;
        };
        if self.ahead.front().is_none_or(|ahead| ahead.index != position.index) {
            self.blocked(position);
            return;
        }
        let leg = self.anchor_for(shot);
        self.note_leg(&leg);
        let deadline = leg.to_pc(shot.scene_ns) + duration_ns(self.stage.config.delivery_delay);
        let now = boottime_now_ns();
        if now < deadline {
            let left = Duration::from_nanos(u64::try_from(deadline - now).unwrap_or(0));
            self.control.pause(left.min(DEADLINE_WAIT));
            return;
        }
        if !self.read_is_done() {
            // Диск медленнее темпа: отставание копится, кадры не теряются.
            return;
        }
        if self
            .producer
            .viewfinder_room(self.epoch())
            .is_some_and(|room| room.free == 0)
        {
            self.blocked(position);
            return;
        }
        self.blocked_since = None;
        let Some(outcome) = self.ahead.pop_front().and_then(|ahead| ahead.ready) else {
            return;
        };
        self.report_gaps(position, shot);
        match outcome {
            Ok(ready) => self.deliver(position, shot, ready, &leg, deadline),
            Err(failure) => self.skip_unreadable(position, shot, &leg, &failure),
        }
    }

    /// Отрезок времени кадра; первому кадру после начала потока или остановки — новый.
    fn anchor_for(&mut self, shot: &Shot) -> Leg {
        if let Some(leg) = &self.anchor {
            return leg.clone();
        }
        let now = boottime_now_ns();
        let leg = match self.role {
            StreamRole::Secondary => {
                let period = self
                    .source
                    .run(shot.run)
                    .map_or(0, |run| 1_000_000_000 / i64::from(run.recorded_fps().max(1)));
                self.own_timeline.begin_leg(
                    self.source.scene(),
                    shot.scene_ns,
                    self.stage.align_to_primary(now, period),
                )
            }
            StreamRole::Primary | StreamRole::Standby => {
                self.stage.timeline.begin_leg(self.source.scene(), shot.scene_ns, now)
            }
        };
        self.anchor = Some(leg.clone());
        leg
    }

    /// Читает вперёд следующие кадры того же отрезка, пока есть свободные буферы.
    fn prefetch(&mut self, position: Position) {
        let (playlist, upcoming) = {
            let director = lock_director(&self.source.director);
            let count = self.stage.config.read_ahead_frames.max(1);
            (Arc::clone(director.playlist()), director.upcoming(count))
        };
        let mut upcoming = upcoming.into_iter();
        // Прочитанное, что больше не впереди (позиция сменилась), возвращает буфер в пул.
        if self.ahead.front().is_some_and(|ahead| ahead.index != position.index) {
            self.ahead.clear();
        }
        for (slot, index) in upcoming.by_ref().enumerate() {
            if let Some(ahead) = self.ahead.get(slot) {
                if ahead.index == index {
                    continue;
                }
                self.ahead.truncate(slot);
            }
            let Some(shot) = playlist.shots.get(index) else { break };
            let Some(frame) = self.source.frame(shot.run, shot.item) else {
                break;
            };
            if frame.layout != self.pool.layout() {
                break;
            }
            let Some(buffer) = self.pool.try_acquire() else { break };
            let outcome = self
                .stage
                .readers
                .read(frame.bytes.clone(), frame.raw_result.clone(), buffer);
            self.ahead.push_back(Ahead {
                index,
                outcome,
                ready: None,
            });
        }
    }

    /// Дочитан ли первый кадр очереди; ждёт не дольше шага ожидания.
    fn read_is_done(&mut self) -> bool {
        let wait = self.stage.config.wait_step;
        let Some(front) = self.ahead.front_mut() else {
            return false;
        };
        if front.ready.is_some() {
            return true;
        }
        match front.outcome.recv_timeout(wait) {
            Ok(outcome) => front.ready = Some(outcome),
            Err(RecvTimeoutError::Timeout) => return false,
            Err(RecvTimeoutError::Disconnected) => {
                front.ready = Some(Err(ReadFailure {
                    reason: "поток чтения оборвался".to_owned(),
                }));
            }
        }
        true
    }

    /// Ждать нечем (буферы на руках) или некуда (очередь полна); слишком долго — поток начинается заново.
    fn blocked(&mut self, position: Position) {
        let now = Instant::now();
        let since = *self.blocked_since.get_or_insert(now);
        let waited = now.saturating_duration_since(since);
        if waited < self.stage.config.stall_restart {
            self.control.pause(self.stage.config.wait_step);
            return;
        }
        self.stage.notices.raise(
            "pace.stall",
            NoticeKind::Pace,
            format!(
                "приложение не забирало кадры {} мс: поток начат заново с кадра {}",
                waited.as_millis(),
                position.index
            ),
        );
        self.restart_stream(position, StreamStartCause::Stalled);
    }

    /// Порядок телефона: буфер потоку кадров, ответ камеры движку, тот же ответ потоку кадров.
    fn deliver(&mut self, position: Position, shot: &Shot, ready: ReadyFrame, leg: &Leg, deadline: i64) {
        let Some(frame) = self.source.frame(shot.run, shot.item) else {
            return;
        };
        let pc_ns = leg.to_pc(shot.scene_ns);
        let epoch = self.epoch();
        let director = Arc::clone(&self.source.director);
        let mut director = lock_director(&director);
        let orders = self.control.orders();
        if orders.stop || !orders.requesting || orders.role != self.role {
            // Остановка или обмен ролей случились, пока кадр ждал: он останется следующим.
            return;
        }
        let number = director.number_for(position.index);
        let outcome = self.producer.offer_frame(
            epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(pc_ns),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(ReplayFrame::new(ready.buffer, self.stage.reaper.clone())),
            },
            Instant::now(),
        );
        let accepted = matches!(outcome, OfferOutcome::PublishedPaired | OfferOutcome::AwaitingResult);
        if accepted {
            if let (Some(result), Some(color)) = (replayed_result(frame, pc_ns, number), frame.color) {
                if self.role == StreamRole::Primary {
                    self.stage.events.deliver(BackendEvent::CaptureCompleted {
                        session: self.generation,
                        result,
                    });
                }
                self.producer.offer_capture_result_with_full_result(
                    epoch,
                    FrameCaptureDetails { result, color },
                    ready.raw_result.map(full_result_handle),
                    Instant::now(),
                );
            }
            director.emitted(position);
        }
        drop(director);
        let lag_ms = lag_ms(deadline, boottime_now_ns());
        self.report_frame(
            frame,
            number,
            pc_ns,
            if accepted {
                FrameOutcome::Delivered
            } else {
                FrameOutcome::Refused
            },
            lag_ms,
            None,
        );
        if !accepted {
            self.control.pause(HOLD_WAIT);
            return;
        }
        if self.role == StreamRole::Primary {
            self.stage.note_primary_frame(pc_ns);
            self.report_status(position, lag_ms);
        }
        self.watch_lag(shot.run, lag_ms);
        if self.role == StreamRole::Secondary && !self.announced {
            self.announced = true;
            self.stage.events.deliver(BackendEvent::SecondaryStreaming {
                session: self.generation,
            });
        }
    }

    /// Кадр не прочитался: он не подаётся, позиция идёт дальше, причина названа.
    fn skip_unreadable(&mut self, position: Position, shot: &Shot, leg: &Leg, failure: &ReadFailure) {
        self.stage.notices.raise(
            "scene.read",
            NoticeKind::NotComparable,
            format!("кадр {} сцены не прочитался: {}", position.index, failure.reason),
        );
        if let Some(frame) = self.source.frame(shot.run, shot.item) {
            self.report_frame(
                frame,
                None,
                leg.to_pc(shot.scene_ns),
                FrameOutcome::ReadFailed,
                0.0,
                Some(failure.reason.clone()),
            );
        }
        lock_director(&self.source.director).emitted(position);
    }

    fn close(mut self) {
        self.ahead.clear();
        let epoch = self.epoch();
        // Роль из приказов: обмен мог случиться, а поток подачи ещё не заметить.
        self.role = self.control.orders().role;
        if self.down.is_none() {
            if self.role == StreamRole::Standby {
                self.producer.end_standby_stream(epoch);
            } else {
                self.producer.end_stream(epoch);
            }
            self.report_stream_ended(epoch);
        }
        if self.role == StreamRole::Primary
            && let Some(leg) = &self.anchor
        {
            self.stage.timeline.end_leg(leg.id, boottime_now_ns());
        }
    }
}

/// Записанный ответ камеры на часах и в номерах прогона. `None` — у кадра ответа нет.
pub(super) fn replayed_result(frame: &MaterialFrame, pc_ns: i64, number: Option<i64>) -> Option<CaptureResultMeta> {
    let mut result = frame.capture?;
    result.sensor_timestamp = Some(SensorTimestamp::from_nanos(pc_ns));
    if let Some(number) = number {
        result.frame_number = FrameNumber(number);
    }
    // Разовые запросы телефона в прогоне не повторяются: их кадры идут как поток, иначе рендер их не покажет, а
    // движок принял бы тап за исполненный.
    result.three_a.origin = RequestOrigin::Repeating;
    Some(result)
}

pub(super) fn duration_ns(duration: Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}

fn lag_ms(deadline: i64, now: i64) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "отставание — миллисекунды для панели и журнала"
    )]
    let lag = (now - deadline).max(0) as f64;
    lag / 1_000_000.0
}
