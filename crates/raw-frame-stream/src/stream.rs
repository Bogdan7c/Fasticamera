//! Поток кадров: вход от производителя, спаривание, раздача потребителям.
//!
//! Публичные типы и ручки; логика — в подмодулях:
//! `hub` (замок и порядок замков), `state` (эпохи, пул), `pairing` (спаривание),
//! `publish` (раздача), `viewfinder_cell` (политика видоискателя), `deferred` (возвраты вне замка).

mod camera_loss_watch;
mod deferred;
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
use camera_contract::frame_passport::{FrameCaptureDetails, FrameSequence, StreamPassport};
use frame_journal::JournalSink;
use serde::Serialize;
use shell_contract::sync_fence::GpuWaitFence;

use crate::config::{RawFrameStreamConfig, RawFrameStreamConfigError};
use crate::counters::StreamAccounting;
use crate::counters::{CameraLossBeforeFrame, CameraLossCounters, RawStreamCounters};
use crate::lease::RawFrameLease;
use crate::pool::{PoolPlan, VideoPoolDemand};
use crate::producer_frame::ProducerFrame;
use crate::ring_pick::{FlashRingPick, RingPick, RingPickRequest};
use crate::viewfinder_pacing::{ViewfinderPacing, ViewfinderPacingSwitch};
pub use hub::FrameArrivalListener;
pub use journal::JournalAttachment;
use viewfinder_cell::CellTake;
pub use viewfinder_cell::{OverflowedFrame, ViewfinderQueueState};

pub use lossless::{
    LosslessFrames, LosslessPoll, LosslessQueuePlan, ReceiveStopped, StreamInterruption, StreamInterruptionCause,
};
pub use standby::{StandbyBegin, StandbyPromotion};

/// Номер сессии потока. Кадры и результаты прошлой эпохи не смешиваются с новой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct StreamEpoch(pub u64);

/// Итог [`RawFrameProducer::begin_stream`]: эпоха и сколько буферов нужно reader-у.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamStart {
    pub epoch: StreamEpoch,
    pub pool: PoolPlan,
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

    pub fn offer_frame(&self, epoch: StreamEpoch, frame: OfferedFrame, now: Instant) -> OfferOutcome {
        self.hub
            .with_state(|state, deferred| state.offer_frame(epoch, frame, now, deferred))
    }

    pub fn offer_capture_result(
        &self,
        epoch: StreamEpoch,
        details: FrameCaptureDetails,
        now: Instant,
    ) -> ResultOutcome {
        self.hub
            .with_state(|state, deferred| state.offer_capture_result(epoch, details, now, deferred))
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
