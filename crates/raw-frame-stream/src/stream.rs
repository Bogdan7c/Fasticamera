//! Поток кадров: вход от производителя, спаривание, раздача потребителям.
//!
//! Публичные типы и ручки; логика — в подмодулях:
//! `hub` (замок и порядок замков), `state` (эпохи, пул), `pairing` (спаривание),
//! `publish` (раздача), `viewfinder_cell` (политика видоискателя), `deferred` (возвраты вне замка).

mod camera_loss_watch;
mod deferred;
mod discard;
mod hub;
mod journal;
mod lossless;
mod pairing;
mod publish;
mod ring_pick;
mod standby;
mod state;
#[cfg(test)]
mod tests;
mod viewfinder_cell;

use std::sync::Arc;
use std::time::Instant;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::flash::FlashShotId;
use camera_contract::frame_passport::{FrameCaptureDetails, FrameSequence, RawFramePassport, StreamPassport};
use camera_contract::raw_metadata::FullCaptureResultHandle;
use frame_journal::JournalSink;
use serde::Serialize;
use shell_contract::sync_fence::GpuWaitFence;

use crate::config::{RawFrameStreamConfig, RawFrameStreamConfigError};
use crate::counters::StreamAccounting;
use crate::counters::{CameraLossBeforeFrame, CameraLossCounters, RawStreamCounters};
use crate::cpu_read::{CpuRead, CpuReadWanted};
use crate::lease::RawFrameLease;
use crate::lock_timing::HubLockCounters;
use crate::pool::{PoolPlan, VideoPoolDemand};
use crate::producer_frame::ProducerFrame;
use crate::ring_pick::{FlashRingPick, RingPick, RingPickRequest};
use crate::viewfinder_pacing::{ViewfinderPacing, ViewfinderPacingSwitch};
pub use hub::FrameArrivalListener;
pub use journal::JournalAttachment;
use viewfinder_cell::CellTake;
pub use viewfinder_cell::{OverflowedFrame, ViewfinderQueueState};

pub use lossless::{
    DiscardedFrames, LosslessFrames, LosslessPoll, LosslessQueuePlan, ReceiveStopped, StreamInterruption,
    StreamInterruptionCause,
};
pub use standby::{StandbyBegin, StandbyPromotion};

/// Номер сессии потока. Кадры и результаты прошлой эпохи не смешиваются с новой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct StreamEpoch(pub u64);

/// Итог [`RawFrameProducer::begin_stream`]: эпоха, сколько буферов нужно reader-у и читать ли его процессором.
///
/// План пула и флаг чтения процессором — ОДНО решение потока на это создание reader-а (E100): камера
/// создаёт reader строго по ним обоим.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamStart {
    pub epoch: StreamEpoch,
    pub pool: PoolPlan,
    /// Решение о чтении кадров процессором для reader-а этой эпохи (из [`RawFrameStream::set_cpu_read_wanted`]).
    pub cpu_read: CpuRead,
}

/// Буфер, который производитель отдаёт в лизинг.
pub struct OfferedFrame {
    /// `AImage_getTimestamp` — та же метка, что `SENSOR_TIMESTAMP` результата.
    pub sensor_timestamp: SensorTimestamp,
    pub acquire_fence: GpuWaitFence,
    pub frame: Box<dyn ProducerFrame>,
}

/// Что стало с предложенным кадром.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferOutcome {
    /// Результат уже был — кадр сразу роздан с метаданными.
    PublishedPaired,
    /// Ждёт свой результат (не дольше `pairing_timeout_ms`).
    AwaitingResult,
    /// Кадр прошлой эпохи или потока нет — отпущен производителю без раздачи.
    StaleEpoch,
    /// Эпоха тёплая (standby): кадр сразу возвращён камере, потребителям не достался.
    ReturnedAsStandby,
}

/// Что стало с предложенным результатом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultOutcome {
    /// Нашёлся кадр с той же меткой — роздан с метаданными.
    PairedWithFrame,
    /// Кадра ещё нет — результат ждёт его.
    Buffered,
    /// Результат без метки сенсора: спарить нельзя, посчитан как неспаренный.
    WithoutTimestamp,
    /// Результат прошлой эпохи — отброшен.
    StaleEpoch,
    /// Эпоха тёплая: результат лежит в её буфере до обмена (старые вытесняются).
    BufferedForStandby,
}

/// Ответ видоискателю.
#[derive(Debug)]
pub enum ViewfinderPoll {
    /// Кадр для этого vsync: самый свежий (`LatestWins`) или старейший непоказанный (буфер с
    /// запасом). Один и тот же кадр не выдаётся дважды.
    NewFrame(RawFrameLease),
    /// Поток идёт, кадра для этого vsync нет (пусто, буфер заполняется или запас исчерпан) —
    /// показывать прежний.
    NoNewFrame,
    /// Потока нет (не начат или остановлен): держать прошлый кадр нельзя — reader ждёт
    /// возврата всех буферов, чтобы удалиться.
    StreamInactive,
}

/// Что ждёт видоискатель в очереди, без выдачи ([`ViewfinderFrames::peek_for_vsync`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ViewfinderPeek {
    /// Следующим будет выдан кадр с этим паспортом; он остаётся в очереди.
    NextFrame(Box<RawFramePassport>),
    /// Поток идёт, в очереди пусто.
    NoNewFrame,
    /// Потока нет (не начат или остановлен), и в очереди пусто.
    StreamInactive,
}

/// Очередь видоискателя глазами производителя ([`RawFrameProducer::viewfinder_room`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewfinderRoom {
    /// Сколько ещё кадров очередь примет, ничего не вытеснив.
    pub free: usize,
    /// Сколько кадров эпохи ещё не забрано: лежат в очереди или ждут свой результат.
    pub occupied: usize,
}

/// Почему потребитель «ни одного молча» не получил кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefectReason {
    /// Очередь потребителя полна — кадр отпущен, это брак записи.
    QueueFull,
}

/// Событие брака: кадр, который не дошёл до потребителя «ни одного молча».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StreamDefect {
    pub sequence: FrameSequence,
    pub sensor_timestamp: SensorTimestamp,
    /// Потери камеры перед этим кадром (как у лизинга): кадр выпал из очереди, но дыра перед ним была.
    pub camera_loss_before: CameraLossBeforeFrame,
    pub reason: DefectReason,
}

use hub::StreamHub;

/// Поток кадров. Создаётся в composition root; производитель и потребители получают свои ручки.
#[derive(Clone)]
pub struct RawFrameStream {
    hub: Arc<StreamHub>,
}

impl RawFrameStream {
    pub fn new(config: RawFrameStreamConfig) -> Self {
        Self {
            hub: Arc::new(StreamHub::new(config)),
        }
    }

    /// Ручка производителя (камера). Можно клонировать для колбэков кадров и результатов.
    pub fn producer(&self) -> RawFrameProducer {
        RawFrameProducer {
            hub: Arc::clone(&self.hub),
        }
    }

    /// Ручка видоискателя (политика — [`ViewfinderPacing`]). Потребитель один; повторный вызов
    /// отдаёт ту же ячейку.
    pub fn viewfinder(&self) -> ViewfinderFrames {
        ViewfinderFrames {
            hub: Arc::clone(&self.hub),
        }
    }

    /// Ручка кольца снимков (`KeepLast(N)`); N считается при каждом `begin_stream` из бюджета.
    pub fn snapshot_ring(&self) -> SnapshotRingFrames {
        SnapshotRingFrames {
            hub: Arc::clone(&self.hub),
        }
    }

    /// Подключает потребителя «ни одного молча» с очередью по плану `plan`. Приём выключен, пока
    /// потребитель сам его не включит. Очередь и кадры в руках потребителя входят в план пула
    /// со следующего `begin_stream`: подключать надо ДО начала потока (или перед его перезапуском).
    pub fn attach_lossless_consumer(&self, plan: LosslessQueuePlan) -> LosslessFrames {
        LosslessFrames::attached(Arc::clone(&self.hub), plan)
    }

    /// Подключает журнал («чёрный ящик»): поток сам отдаёт ему `camera_frame` на каждый опубликованный кадр и
    /// `frame_lost{camera_lost}` на каждую потерю кадров камерой. Запись отдаётся после отпускания замка хаба,
    /// без ожидания; поведение и счётчики потока от журнала не зависят. Подключение разовое: пока не вызвано,
    /// журнала нет. Зовёт владелец потока (composition root) один раз после создания.
    pub fn attach_journal(&self, sink: JournalSink) -> JournalAttachment {
        self.hub.attach_journal(sink)
    }

    pub fn counters(&self) -> RawStreamCounters {
        self.hub.accounting.snapshot()
    }

    /// Замеры замка хаба (ожидание и удержание потоком камеры и остальными, E101). Отдельно от
    /// [`Self::counters`]: там счёт событий, сравнимый на равенство, а здесь время.
    pub fn hub_lock_counters(&self) -> HubLockCounters {
        self.hub.accounting.hub_lock_snapshot()
    }

    /// Потери камеры с создания потока: дыры в метках сенсора показываемой эпохи (не исчерпания пула).
    pub fn camera_losses(&self) -> CameraLossCounters {
        self.hub.accounting.camera_loss_snapshot()
    }

    /// Переключает политику видоискателя на ходу (A/B на телефоне, решение 53). Зовёт только
    /// владелец потока (composition root). Лизинги не теряются и не выдаются дважды: при переходе
    /// к `LatestWins` в ячейке остаётся самый новый кадр (прочие — `dropped_superseded`), при
    /// переходе к буферу он заново заполняется. План пула не меняется: он уже рассчитан на обе.
    pub fn set_viewfinder_pacing(&self, pacing: ViewfinderPacing) -> ViewfinderPacingSwitch {
        self.hub
            .with_state(|state, deferred| state.viewfinder.switch_to(pacing, &state.accounting, deferred))
    }

    /// Действующая политика видоискателя.
    pub fn viewfinder_pacing(&self) -> ViewfinderPacing {
        self.hub.with_state(|state, _| state.viewfinder.pacing())
    }

    /// Задаёт число кадров look-ahead для видеостабилизации (`0..=8`).
    ///
    /// Вступает в силу со следующего `begin_stream` / перезапуска потока, чтобы `maxImages`
    /// ридера вмещал буферизованные `RawFrameLease` без копий и без голодания камеры.
    pub fn set_video_look_ahead_frames(&self, frames: u32) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStreamConfig::check_video_look_ahead_frames(frames)?;
        self.hub.with_state(|state, _| {
            state.config.video_look_ahead_frames = frames;
        });
        Ok(())
    }

    /// Задаёт потребность пула взведённого видеопути целиком (look-ahead и шаги в полёте), атомарно: либо оба
    /// значения проверены и приняты, либо не меняется ничего. Вступает в силу со следующего `begin_stream`.
    /// Снятие взвода — `VideoPoolDemand::default()`.
    pub fn set_video_pool_demand(&self, demand: VideoPoolDemand) -> Result<(), RawFrameStreamConfigError> {
        RawFrameStreamConfig::check_video_look_ahead_frames(demand.look_ahead_frames)?;
        RawFrameStreamConfig::check_video_in_flight_frames(demand.in_flight_frames)?;
        self.hub.with_state(|state, _| {
            state.config.video_look_ahead_frames = demand.look_ahead_frames;
            state.config.video_in_flight_frames = demand.in_flight_frames;
            state.config.video_queue_demand = demand.queue;
        });
        Ok(())
    }

    /// Действующая потребность пула видеопути.
    pub fn video_pool_demand(&self) -> VideoPoolDemand {
        self.hub.with_state(|state, _| VideoPoolDemand {
            look_ahead_frames: state.config.video_look_ahead_frames,
            in_flight_frames: state.config.video_in_flight_frames,
            queue: state.config.video_queue_demand,
        })
    }

    /// Желание «читать кадры процессором» (сцена «RAW Scene»). Вступает в силу со следующего `begin_stream`
    /// (основной, вторичный и тёплый потоки решают каждый при своём начале): идущий поток не пересобирается,
    /// поэтому после смены желания владелец просит движок камеры перезапустить поток.
    pub fn set_cpu_read_wanted(&self, wanted: CpuReadWanted) {
        self.hub.with_state(|state, _| state.cpu_read_wanted = wanted);
    }

    /// Действующее желание чтения процессором (то, что получит следующий `begin_stream`).
    pub fn cpu_read_wanted(&self) -> CpuReadWanted {
        self.hub.with_state(|state, _| state.cpu_read_wanted)
    }

    /// С каким решением о чтении процессором собран ПОКАЗЫВАЕМЫЙ поток; `None` — потока нет (не начат или
    /// закончен). В отличие от [`Self::cpu_read_wanted`] (желание на следующий поток) говорит о том, что идёт
    /// сейчас: расхождение двух значений означает, что потоку нужен перезапуск (E100).
    pub fn shown_cpu_read(&self) -> Option<CpuRead> {
        self.hub
            .with_state(|state, _| state.active.then_some(state.shown_cpu_read))
    }

    /// Учтены ли в пуле ПОКАЗЫВАЕМОГО потока буферы всех подключённых очередей «ни одного молча»; `None` — потока нет.
    ///
    /// Пул считается один раз, при начале потока. Потребитель, подключённый позже, места в нём не получил: его очередь
    /// отняла бы буферы у видоискателя и записи. `false` — потоку нужен перезапуск.
    pub fn shown_pool_fits_lossless_queues(&self) -> Option<bool> {
        self.hub.with_state(|state, _| {
            let pool = state.active.then_some(state.reader_pool).flatten()?;
            Some(pool.has_room_for_lossless(state.lossless.pool_slots()))
        })
    }

    /// Паспорт показываемого потока (размер буфера, формат, частота); `None` — потока нет.
    pub fn shown_stream_passport(&self) -> Option<Arc<StreamPassport>> {
        self.hub
            .with_state(|state, _| state.active.then(|| state.passport.clone()).flatten())
    }

    /// Номер, который получит следующий опубликованный кадр (счёт идёт через всю жизнь хаба, смена потока его не
    /// обнуляет). Всё, что уже опубликовано, имеет номер строго меньше. Граница сцены выбирается впереди него.
    pub fn next_frame_sequence(&self) -> FrameSequence {
        self.hub.with_state(|state, _| FrameSequence(state.next_sequence))
    }

    /// Текущий запас кадров look-ahead для видеостабилизации.
    pub fn video_look_ahead_frames(&self) -> u32 {
        self.hub.with_state(|state, _| state.config.video_look_ahead_frames)
    }
}

/// Вход потока для камеры. Все методы короткие и не ждут других потоков (зовутся из колбэков NDK).
#[derive(Clone)]
pub struct RawFrameProducer {
    hub: Arc<StreamHub>,
}

impl RawFrameProducer {
    /// Новая сессия камеры: всё, что держала прошлая эпоха в ожидании/ячейке/кольце, отпускается;
    /// возвращает эпоху и план пула для `maxImages`.
    pub fn begin_stream(&self, passport: Arc<StreamPassport>) -> StreamStart {
        self.hub
            .with_state(|state, deferred| state.begin_stream(passport, deferred))
    }

    /// Тёплая эпоха для второй камеры: номер из общего счётчика и ПОЛНЫЙ план пула (после обмена
    /// её reader станет показываемым). Показываемую эпоху не трогает. Сверх `max_standby_streams`
    /// — [`StandbyBegin::LimitReached`], ничего не создаётся.
    pub fn begin_standby_stream(&self, passport: Arc<StreamPassport>) -> StandbyBegin {
        self.hub.with_state(|state, _| state.begin_standby_stream(passport))
    }

    /// Конец тёплой эпохи: накопленные результаты отпускаются. Чужая или закрытая — no-op.
    pub fn end_standby_stream(&self, epoch: StreamEpoch) {
        self.hub.with_state(|state, _| state.end_standby_stream(epoch))
    }

    /// Атомарный обмен: тёплая становится показываемой, прежняя показываемая — тёплой. Всё, что
    /// держала прежняя показываемая, отпускается без показа; `StreamInactive` из-за обмена не бывает.
    pub fn promote_standby(&self, standby_epoch: StreamEpoch) -> StandbyPromotion {
        self.hub
            .with_state(|state, deferred| state.promote_standby(standby_epoch, deferred))
    }

    /// Пошаговый прогон на ПК, темп «как на телефоне» (E51): кадр с меткой `sensor_timestamp` эпохи `epoch` телефон
    /// вытеснил из очереди видоискателя. Предупредить ДО его подачи: кадр опубликуется как обычно (кольцо, очереди
    /// «ни одного молча», паспорт с ответом камеры), а из ячейки видоискателя тут же уйдёт переполнением — именно
    /// этот кадр, а не старейший. Чужая эпоха — no-op. На телефоне метода нет: там очередь переполняется сама.
    #[cfg(not(target_os = "android"))]
    pub fn expect_viewfinder_overflow(&self, epoch: StreamEpoch, sensor_timestamp: SensorTimestamp) {
        self.hub.with_state(|state, _| {
            if state.accepts(epoch) {
                state.phone_overflow = Some(sensor_timestamp);
            }
        })
    }

    pub fn offer_frame(&self, epoch: StreamEpoch, frame: OfferedFrame, now: Instant) -> OfferOutcome {
        self.hub
            .with_camera_state(|state, deferred| state.offer_frame(epoch, frame, now, deferred))
    }

    pub fn offer_capture_result(
        &self,
        epoch: StreamEpoch,
        details: FrameCaptureDetails,
        now: Instant,
    ) -> ResultOutcome {
        self.offer_capture_result_with_full_result(epoch, details, None, now)
    }

    /// То же, что [`Self::offer_capture_result`], но вместе с ручкой ПОЛНОГО ответа камеры (сцена, E97).
    /// Ручка спаривается с кадром по тому же `SENSOR_TIMESTAMP`, что и `details`, и доступна у лизинга через
    /// `RawFrameLease::full_capture_result`; поток её не разбирает и не копирует. `None` — копия выключена.
    pub fn offer_capture_result_with_full_result(
        &self,
        epoch: StreamEpoch,
        details: FrameCaptureDetails,
        full_result: Option<FullCaptureResultHandle>,
        now: Instant,
    ) -> ResultOutcome {
        self.hub
            .with_camera_state(|state, deferred| state.offer_capture_result(epoch, details, full_result, now, deferred))
    }

    /// Reader ответил «все буферы на руках» — посчитать (`dropped_pool_exhausted`). Это не потеря кадра:
    /// кадр остаётся в очереди reader-а и будет предложен следующим проходом слива.
    pub fn note_pool_exhausted(&self, epoch: StreamEpoch) {
        self.hub.with_state(|state, _| {
            // Считаем только текущую эпоху: отказ reader-а прошлой сессии к новой не относится.
            if state.accepts(epoch) {
                StreamAccounting::bump(&state.accounting.dropped_pool_exhausted);
            } else {
                // Тёплая эпоха считается отдельно; чужая — не считается нигде.
                state.note_standby_pool_exhausted(epoch);
            }
        })
    }

    /// Сколько ещё кадров эпохи `epoch` очередь видоискателя примет, ничего не вытеснив, при действующей политике, и
    /// сколько её кадров ещё не забрано.
    ///
    /// Нужен производителю, который умеет ждать (проигрыватель записи): настоящая камера не ждёт и метод не зовёт.
    /// Пустоту очереди по свободному месту не угадать: ёмкость меняется посреди потока (фото ↔ видео). `None` —
    /// эпоха не показываемая (тёплая, закрытая, чужая): очереди у неё нет и ждать нечего.
    pub fn viewfinder_room(&self, epoch: StreamEpoch) -> Option<ViewfinderRoom> {
        self.hub.with_state(|state, _| {
            state.accepts(epoch).then(|| ViewfinderRoom {
                free: state.viewfinder.room().saturating_sub(state.pending.len()),
                occupied: state.viewfinder.queued() + state.pending.len(),
            })
        })
    }

    /// Владелец запроса (бэкенд камеры) намеренно остановил повторяющийся запрос эпохи `epoch` (пауза
    /// потока, «поток не нужен»): кадры, что ещё придут (хвост запроса в пути, разовые снимки), не судятся
    /// как потери камеры — темпа больше нет. Сессия и эпоха при этом живут. Чужая эпоха — no-op.
    pub fn note_repeating_request_stopped(&self, epoch: StreamEpoch) {
        self.hub
            .with_state(|state, deferred| state.note_repeating_request_stopped(epoch, deferred))
    }

    /// Повторяющийся запрос эпохи `epoch` снова пошёл после остановки: опора темпа начинается с нуля,
    /// и интервал «длиной в паузу» потерей не считается. Звать ДО отправки запроса камере: первый кадр
    /// может прийти раньше, чем вернётся вызов. Смена параметров идущего запроса — НЕ возобновление
    /// (опора не сбрасывается). Чужая эпоха — no-op.
    pub fn note_repeating_request_resumed(&self, epoch: StreamEpoch) {
        self.hub
            .with_state(|state, deferred| state.note_repeating_request_resumed(epoch, deferred))
    }

    /// Пиксели кадра скопированы через CPU (отладочная проба инварианта 1).
    pub fn note_cpu_copy(&self) {
        StreamAccounting::bump(&self.hub.accounting.cpu_copies)
    }

    /// Отпустить кадры, чьё ожидание пары истекло к `now` (зовётся и из опроса видоискателя).
    pub fn expire_pending(&self, now: Instant) {
        self.hub
            .with_state(|state, deferred| state.expire_pending(now, deferred))
    }

    /// Сессия закончилась: ожидающие пары кадры отпускаются (`frames_missing_meta_stopped`),
    /// ячейка (`viewfinder_flushed`) и кольцо пустеют, видоискатель получает `StreamInactive`.
    pub fn end_stream(&self, epoch: StreamEpoch) {
        self.hub.with_state(|state, deferred| state.end_stream(epoch, deferred))
    }
}

/// Потребитель видоискателя (политика — [`ViewfinderPacing`]).
pub struct ViewfinderFrames {
    hub: Arc<StreamHub>,
}

impl ViewfinderFrames {
    /// Кадр для ОДНОГО показа на vsync. Звать ровно один раз на кадр, который будет показан:
    /// при буфере с запасом каждый вызов расходует кадр очереди, лишний опрос «съел» бы кадр
    /// следующего vsync. Попутно истекают ожидания пары к `now`.
    pub fn poll_for_vsync(&self, now: Instant) -> ViewfinderPoll {
        self.hub.with_state(|state, deferred| {
            state.expire_pending(now, deferred);
            match state.viewfinder.take(state.active, &state.accounting) {
                CellTake::Frame(lease) => ViewfinderPoll::NewFrame(lease),
                CellTake::Nothing if state.active => ViewfinderPoll::NoNewFrame,
                CellTake::Nothing => ViewfinderPoll::StreamInactive,
            }
        })
    }

    /// Какой кадр [`Self::poll_for_vsync`] выдал бы следующим при [`ViewfinderPacing::EveryFrame`], БЕЗ выдачи: очередь,
    /// счётчики и лизинги не меняются. В других режимах это самый старый кадр очереди: `LatestWins` выдаёт самый новый, а
    /// буфер с запасом может ещё ничего не выдать.
    /// Видеопуть спрашивает это, когда до шага кадра нужно занять чем-то ещё общее кольцо GPU (заполнитель перехода):
    /// кадр, для которого места не осталось, просто ждёт в очереди. Попутно истекают ожидания пары к `now`, как и при
    /// выдаче. Ответ и состояние потока читаются под одним замком: «пусто» и «потока нет» не перепутать.
    pub fn peek_for_vsync(&self, now: Instant) -> ViewfinderPeek {
        self.hub.with_state(|state, deferred| {
            state.expire_pending(now, deferred);
            match state.viewfinder.next_queued_passport() {
                Some(passport) => ViewfinderPeek::NextFrame(Box::new(passport.clone())),
                None if state.active => ViewfinderPeek::NoNewFrame,
                None => ViewfinderPeek::StreamInactive,
            }
        })
    }

    /// Подписывает слушателя на приход кадров в очередь этого видоискателя (`None` — отписать). Слушатель вызывается
    /// из потока камеры сразу после приёма кадра, вне замков хаба; он обязан быть коротким и не блокироваться.
    pub fn set_arrival_listener(&self, listener: Option<Arc<dyn FrameArrivalListener>>) {
        self.hub.set_arrival_listener(listener);
    }

    /// Лежит ли в очереди видоискателя хотя бы один кадр (без выдачи: кадр остаётся в очереди). Видеопуть спрашивает
    /// это перед шагом, чтобы не ждать ресурс кодера, когда шага всё равно не будет.
    pub fn has_queued_frame(&self) -> bool {
        self.hub.with_state(|state, _| state.viewfinder.queued() > 0)
    }

    /// Метка сенсора (нс) кадра, который очередь видоискателя выдаст следующим, без выдачи: кадр остаётся в очереди.
    /// Видеопуть спрашивает это перед записью дубля кадра: дубль, чей слот позже метки следующего живого кадра,
    /// заставил бы охрану монотонности отбросить живой кадр. `None` — очередь пуста.
    pub fn next_queued_sensor_timestamp_ns(&self) -> Option<i64> {
        self.hub
            .with_state(|state, _| state.viewfinder.next_queued_sensor_timestamp_ns())
    }

    /// Глубина очереди и переполнения `EveryFrame` с прошлого чтения одним обращением к ячейке (забирает
    /// счётчики переполнения, как [`Self::take_overflow_count`]). Рендер зовёт на входе в каждое пробуждение.
    pub fn take_queue_state(&self) -> ViewfinderQueueState {
        self.hub.with_state(|state, _| state.viewfinder.take_queue_state())
    }

    /// Переключает политику видоискателя со стороны рендера (взвод видеопути D1 включает
    /// [`ViewfinderPacing::EveryFrame`], снятие взвода возвращает прежнюю). Лизинги не теряются.
    pub fn set_pacing(&self, pacing: ViewfinderPacing) -> ViewfinderPacingSwitch {
        self.hub
            .with_state(|state, deferred| state.viewfinder.switch_to(pacing, &state.accounting, deferred))
    }

    /// Действующая политика видоискателя.
    pub fn pacing(&self) -> ViewfinderPacing {
        self.hub.with_state(|state, _| state.viewfinder.pacing())
    }

    /// Сколько кадров отпущено переполнением политики `EveryFrame` с прошлого вызова (рендер встал дольше, чем
    /// вмещает очередь). Видеопуть считает их потерями камеры записи.
    pub fn take_overflow_count(&self) -> u64 {
        self.hub.with_state(|state, _| state.viewfinder.take_overflow_count())
    }
}

/// Потребитель кольца снимков (`KeepLast(N)`).
pub struct SnapshotRingFrames {
    hub: Arc<StreamHub>,
}

impl SnapshotRingFrames {
    /// Текущая ёмкость кольца (0 — выключено).
    pub fn capacity(&self) -> usize {
        self.hub.with_state(|state, _| state.ring_capacity)
    }

    /// Неразрушающий выбор одного кадра для снимка (решение 139): кольцо сохраняет свою долю
    /// и вытесняет кадр как обычно, наружу уходит отдельная доля — её надо вернуть явно.
    /// Правило выбора и замены — в [`RingPickRequest`]/[`RingPick`] и `stream/ring_pick.rs`.
    pub fn pick(&self, request: RingPickRequest) -> RingPick {
        self.hub.with_state(|state, _| state.pick_from_ring(request))
    }

    /// Атомарный выбор целевого кадра и до `max_predecessors` годных предшественников для
    /// разбега шумодава снимка (от старых к новым). Кольцо сохраняет свои доли.
    pub fn pick_with_predecessors(
        &self,
        request: RingPickRequest,
        max_predecessors: usize,
    ) -> crate::ring_pick::RingPickWithPredecessors {
        self.hub
            .with_state(|state, _| state.pick_from_ring_with_predecessors(request, max_predecessors))
    }

    /// Найти в кольце кадр разового запроса со вспышкой снимка `shot` (14d): строго по метке
    /// запроса, без замены другим кадром. Доля отдельная, её надо вернуть явно.
    pub fn pick_flash_frame(&self, shot: FlashShotId) -> FlashRingPick {
        self.hub.with_state(|state, _| state.pick_flash_frame_from_ring(shot))
    }

    /// Забрать все кадры кольца, от старых к новым.
    pub fn take_all(&self) -> Vec<RawFrameLease> {
        self.hub.with_state(|state, _| state.ring.drain(..).collect())
    }
}
