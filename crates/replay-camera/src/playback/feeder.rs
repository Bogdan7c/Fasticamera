//! Поток подачи одной сессии камеры: кадр сцены — в буфер, в темпе часов сцены, тем же порядком вызовов, что на
//! телефоне.
//!
//! Порядок на кадр: `offer_frame` → `CaptureCompleted` движку → `offer_capture_result_with_full_result`. Подача не
//! обгоняет приложение: ждёт свободный буфер пула и место в очереди видоискателя; отставание копится, кадры не
//! теряются. Роль сессии (основная, тёплая, вторая) меняется приказом бэкенда.
//!
//! На стоп-кадре тем же порядком снова и снова идёт последний кадр с растущими меткой и номером. Всё, что РЕШАЕТ по
//! времени, спрашивает часы сцены; по настоящим часам здесь только замер темпа и порог пометки об отставании.
//!
//! Поток подачи — участник очереди ходов (`shell_contract::turns`): под пошаговым водителем он работает только в свой
//! ход и подаёт кадр по заказу (`feeder_stepped`).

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
use shell_contract::time_source::TimeSource;
use shell_contract::turns;

use super::director::{Position, Take};
use super::feeder_report::FrameReport;
use super::feeder_steps::ExactStep;
use super::feeder_streams::open_stream;
use super::feeder_timing::{FollowerHold, FrameTiming};
use super::frame::{ReplayFrame, full_result_handle};
use super::lag::LagWatch;
use super::pace::PaceMeter;
use super::playlist::Shot;
use super::pool::FramePool;
use super::reader::{PendingRead, ReadFailure, ReadOutcome, ReadyFrame};
use super::session::{Control, FeedSource, SessionError, SessionStart};
use super::stage::Stage;
use super::stepping::LaneId;
use super::transport::lock_director;
use crate::journal::{FrameOutcome, StreamRole, StreamStartCause};
use crate::material::MaterialFrame;
use crate::timeline::{Leg, LegId, PlaybackTimeline};

/// Как долго спит поток без дела: любой приказ будит его раньше.
pub(super) const IDLE_WAIT: Duration = Duration::from_millis(50);
/// Как часто замерший материал проверяет, не велели ли идти снова (команды панели его не будят).
pub(super) const HOLD_WAIT: Duration = Duration::from_millis(5);
/// Самый долгий сон до срока кадра: чтобы смена позиции командой панели не ждала долго.
const DEADLINE_WAIT: Duration = Duration::from_millis(20);

/// Чем кончилась подача прочитанного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    /// Кадр у потока кадров под номером камеры `number`.
    Delivered { number: Option<i64> },
    /// Поток кадров его не принял или камера перестала его ждать.
    NotTaken,
}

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
    pub(super) index: usize,
    pub(super) outcome: PendingRead,
    /// Ответ, уже забранный из приёмника, но не поданный.
    pub(super) ready: Option<ReadOutcome>,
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
    /// Метка прогона последнего поданного кадра этого отсчёта: от неё идут повторы стоп-кадра.
    pub(super) last_pc_ns: Option<i64>,
    /// Свои отрезки второй камеры, играющей не в такт основной.
    pub(super) own_timeline: PlaybackTimeline,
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
    /// Держит ли эта камера, идущая второй, прыжки часов основной.
    pub(super) follower_hold: FollowerHold,
    /// Событие «поток идёт» тёплой или второй камеры уже послано.
    pub(super) announced: bool,
    pub(super) seen_resumes: u64,
    /// Сколько точных шагов эта камера, идущая второй, уже повторила за основной.
    pub(super) followed_steps: u64,
    /// Дыры, уже названные: поколение и кадр.
    pub(super) reported_gaps: Option<(u64, usize)>,
    /// Место этого потока в таблице пошаговой подачи.
    pub(super) lane: LaneId,
    /// Сколько поспать после этого шага; `None` — шаг кончился делом, спать незачем.
    pub(super) rest: Option<Duration>,
    /// Ожидание «дел нет». Живёт, пока поток ничего не сделал: по новому ожиданию водитель узнаёт о работе.
    pub(super) idle: Option<turns::Wait>,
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
            last_pc_ns: None,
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
            follower_hold: FollowerHold::default(),
            announced: false,
            seen_resumes: 0,
            followed_steps: stage.transport.frozen_steps_done(),
            reported_gaps: None,
            lane: stage.transport.stepping().open_lane(start.camera.clone()),
            rest: None,
            idle: None,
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

    /// Дело одного шага.
    pub(super) fn advance(&mut self) -> bool {
        let orders = self.control.orders();
        if orders.stop {
            return false;
        }
        if self.failed {
            self.forget_follower_due();
            self.pause(IDLE_WAIT);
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
                self.stage.timeline.end_leg(leg.id, self.stage.time.boottime_ns());
            }
            self.last_pc_ns = None;
            self.forget_follower_due();
            self.blocked_since = None;
            self.forget_lag();
            self.pause(IDLE_WAIT);
            return true;
        }
        if orders.resumes != self.seen_resumes {
            // Запрос стоял: прошедшее время материалу не принадлежит.
            self.seen_resumes = orders.resumes;
            if self.role != StreamRole::Standby {
                self.anchor = None;
                self.last_pc_ns = None;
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
        let step = self.exact_step();
        let (position, holding) = {
            let mut director = lock_director(&self.source.director);
            director.set_exact_step(step == ExactStep::Due);
            let position = director.peek();
            (position, director.is_holding())
        };
        self.note_end_of_scene(holding);
        let stepped = self.is_stepped();
        // Под водителем повторять кадр за концом незачем: отрезок сыгран.
        if stepped && position.is_none_or(|position| holding && position.take == Take::Repeat) {
            self.offer_finished();
            return;
        }
        if step == ExactStep::Due && position.is_none_or(|position| position.take == Take::Repeat) {
            self.step_has_nowhere_to_go();
            return;
        }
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
        if position.take == Take::Advance && position.index != self.live.began_at && self.paused_before(position) {
            if self.drained() {
                self.report_paused(position);
                self.restart_stream(position, StreamStartCause::RecordingResumed);
            }
            return;
        }
        if stepped {
            self.feed_stepped(position);
        } else {
            self.feed(position, step);
        }
    }

    /// Подавать нечего: материал кончился раньше, чем эта камера отдала хоть кадр.
    pub(super) fn hold(&mut self) {
        if self.role == StreamRole::Primary {
            self.report_holding();
            // Отрезок кончается один раз: повторные вызовы сдвигали бы его конец, и датчики шли бы дальше.
            if let Some(leg) = self.anchor.take() {
                self.stage.timeline.end_leg(leg.id, self.stage.time.boottime_ns());
            }
        }
        self.drop_ahead(0);
        self.blocked_since = None;
        self.forget_follower_due();
        self.forget_lag();
        self.pause(HOLD_WAIT);
    }

    /// Вторая камера, идущая за основной, перестаёт держать её прыжки.
    pub(super) fn forget_follower_due(&self) {
        if self.role == StreamRole::Secondary {
            self.stage.set_follower_due(None);
        }
    }

    /// Готовит кадр позиции и подаёт его, когда пришло время и приложению есть куда его принять.
    fn feed(&mut self, position: Position, step: ExactStep) {
        self.prefetch(position);
        let playlist = Arc::clone(lock_director(&self.source.director).playlist());
        let Some(shot) = playlist.shots.get(position.index) else {
            return;
        };
        if self.ahead.front().is_none_or(|ahead| ahead.index != position.index) {
            self.blocked(position);
            return;
        }
        // На стоящих часах камеры ждут команды шага, а не срока. Прыжки основной вторая при этом не держит: иначе
        // названный ею срок, который без шага уже не подать, остановил бы основную навсегда.
        if step == ExactStep::Awaited {
            self.forget_follower_due();
            self.pause(self.stage.time.real_wait(Duration::ZERO));
            return;
        }
        let timing = self.timing_for(position, shot);
        self.note_leg(&timing.leg);
        let deadline = timing.pc_ns + duration_ns(self.stage.config.delivery_delay);
        // Часы точным шагом двигает только основная: вторая подаёт свой кадр, не дожидаясь срока.
        let jumps = match step {
            ExactStep::Due => self.role == StreamRole::Primary,
            ExactStep::ClockRuns | ExactStep::Awaited => self.runs_unlimited(position),
        };
        if step == ExactStep::Due {
            self.forget_follower_due();
        } else {
            self.note_follower_due(deadline);
        }
        let now = self.stage.time.boottime_ns();
        if step == ExactStep::ClockRuns && !jumps && now < deadline {
            let left = Duration::from_nanos(u64::try_from(deadline - now).unwrap_or(0));
            self.pause(self.stage.time.real_wait(left).min(DEADLINE_WAIT));
            return;
        }
        if !self.read_is_done() {
            // Диск медленнее темпа: отставание копится, кадры не теряются.
            return;
        }
        let room = self.producer.viewfinder_room(self.epoch());
        if room.is_some_and(|room| room.free == 0) {
            self.blocked(position);
            return;
        }
        if room.is_some_and(|room| room.occupied == 0) {
            self.follower_hold.note_drained();
        }
        self.blocked_since = None;
        // Часы прыгают только тогда, когда кадр прочитан и приложению есть куда его принять.
        if jumps && !self.jump_to(deadline) {
            return;
        }
        let Some(outcome) = self.ahead.pop_front().and_then(|ahead| ahead.ready) else {
            return;
        };
        if position.take == Take::Advance {
            self.report_gaps(position, shot);
        }
        match outcome {
            // Живой режим итогом не пользуется: всё нужное подача уже записала сама.
            Ok(ready) => {
                self.deliver(position, step, shot, ready, &timing, deadline);
            }
            Err(failure) => self.skip_unreadable(position, shot, &timing, &failure),
        }
    }

    /// Читает вперёд следующие кадры того же отрезка, пока есть свободные буферы.
    pub(super) fn prefetch(&mut self, position: Position) {
        let (playlist, upcoming) = {
            let director = lock_director(&self.source.director);
            let count = self.stage.config.read_ahead_frames.max(1);
            (Arc::clone(director.playlist()), director.upcoming(count))
        };
        let mut upcoming = upcoming.into_iter();
        // Прочитанное, что больше не впереди (позиция сменилась), возвращает буфер в пул.
        if self.ahead.front().is_some_and(|ahead| ahead.index != position.index) {
            self.drop_ahead(0);
        }
        for (slot, index) in upcoming.by_ref().enumerate() {
            if let Some(ahead) = self.ahead.get(slot) {
                if ahead.index == index {
                    continue;
                }
                self.drop_ahead(slot);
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

    /// Ждать нечем (буферы на руках) или некуда (очередь полна); слишком долго по часам сцены — поток начинается
    /// заново. На стоящих часах срок не идёт.
    pub(super) fn blocked(&mut self, position: Position) {
        let now = self.stage.time.instant();
        let since = *self.blocked_since.get_or_insert(now);
        let waited = now.saturating_duration_since(since);
        // Пока приложение медлит в пределах срока простоя, основная ждёт вторую: иначе убегала бы от неё при каждой
        // полной очереди. На стоящих часах срок не идёт, поэтому точный шаг вторую не ждёт.
        if waited < self.stage.config.stall_restart {
            if self.stage.time.is_frozen() {
                self.forget_follower_due();
            }
            self.pause(self.stage.config.wait_step);
            return;
        }
        // Вторую камеру не берут вовсе: основная из-за этого вставать не должна.
        self.follower_hold.release();
        self.forget_follower_due();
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
    pub(super) fn deliver(
        &mut self,
        position: Position,
        step: ExactStep,
        shot: &Shot,
        ready: ReadyFrame,
        timing: &FrameTiming,
        deadline: i64,
    ) -> Delivery {
        let source = Arc::clone(&self.source);
        let Some(frame) = source.frame(shot.run, shot.item) else {
            return Delivery::NotTaken;
        };
        let pc_ns = timing.pc_ns;
        if let Some(horizon_ns) = timing.still_horizon_ns {
            // Неподвижные отсчёты датчиков обязаны накрыть окно повтора до того, как он дойдёт до приложения.
            self.timeline_of_role().extend_still(timing.leg.id, horizon_ns);
            // Под водителем отсчёты отдаёт только он.
            if !self.is_stepped() {
                self.stage.timeline.pump_sensors();
            }
        }
        let epoch = self.epoch();
        let director = Arc::clone(&self.source.director);
        let mut director = lock_director(&director);
        let orders = self.control.orders();
        if orders.stop || !orders.requesting || orders.role != self.role {
            // Остановка или обмен ролей случились, пока кадр ждал: он останется следующим.
            return Delivery::NotTaken;
        }
        let number = director.number_for(position.index);
        // Объявление — раньше кадра: иначе рендер принял бы его, ещё не зная, что материал начался.
        if self.role == StreamRole::Primary && position.index == 0 && position.take == Take::Advance {
            self.stage.material_start.announce(pc_ns);
        }
        let outcome = self.producer.offer_frame(
            epoch,
            OfferedFrame {
                sensor_timestamp: SensorTimestamp::from_nanos(pc_ns),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(ReplayFrame::new(ready.buffer, self.stage.reaper.clone())),
            },
            self.stage.time.instant(),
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
                    self.stage.time.instant(),
                );
            }
            director.emitted(position);
            self.follower_hold.note_offered();
        }
        let repeat = (accepted && position.take == Take::Repeat).then(|| director.repeats());
        drop(director);
        let lag_ms = lag_ms(deadline, self.stage.time.boottime_ns());
        self.report_frame(
            frame,
            FrameReport {
                number,
                pc_ns,
                outcome: if accepted {
                    FrameOutcome::Delivered
                } else {
                    FrameOutcome::Refused
                },
                lag_ms,
                repeat,
                error: None,
            },
        );
        if accepted {
            self.last_pc_ns = Some(pc_ns);
            // Гасит заказ только кадр, поданный ради шага: часы могли остановить, пока шёл обычный кадр или повтор
            // стоп-кадра, и тогда заказанный кадр ещё впереди.
            if step == ExactStep::Due {
                self.note_exact_step_done();
            }
        }
        if !accepted {
            self.pause(HOLD_WAIT);
            return Delivery::NotTaken;
        }
        self.note_work();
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
        Delivery::Delivered { number }
    }

    /// Кадр не прочитался: он не подаётся, позиция идёт дальше, причина названа.
    pub(super) fn skip_unreadable(
        &mut self,
        position: Position,
        shot: &Shot,
        timing: &FrameTiming,
        failure: &ReadFailure,
    ) {
        self.stage.notices.raise(
            "scene.read",
            NoticeKind::NotComparable,
            format!("кадр {} сцены не прочитался: {}", position.index, failure.reason),
        );
        if let Some(frame) = self.source.frame(shot.run, shot.item) {
            self.report_frame(
                frame,
                FrameReport {
                    number: None,
                    pc_ns: timing.pc_ns,
                    outcome: FrameOutcome::ReadFailed,
                    lag_ms: 0.0,
                    repeat: None,
                    error: Some(failure.reason.clone()),
                },
            );
        }
        lock_director(&self.source.director).skipped(position);
    }

    fn close(mut self) {
        self.drop_ahead(0);
        self.stage.transport.stepping().close_lane(self.lane);
        self.forget_follower_due();
        // Камеры больше нет — держать темп жизни из-за конца сцены некому.
        self.note_end_of_scene(false);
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
            self.stage.timeline.end_leg(leg.id, self.stage.time.boottime_ns());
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
