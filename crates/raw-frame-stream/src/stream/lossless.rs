//! Потребитель «ни одного молча» (`NeverDropSilently`): очередь, приём вкл/выкл, прерывание потока.
//!
//! # Владение
//! Все очереди потребителей живут в [`LosslessQueues`] (поле `HubState::lossless`); наружу — только
//! ручка [`LosslessFrames`]. Остальной хаб (`publish`, `release_everything`, план пула) говорит
//! с очередями намерениями (`offer`, `interrupt_all`, `pool_slots`), а не лезет в поля.
//!
//! # Инварианты
//! * Приём ВЫКЛЮЧЕН сразу после подключения. Пока он выключен, кадр очереди не раздаётся, брак
//!   не считается и буфер пула не занимается (кадр остаётся только у остальных потребителей).
//! * Очередь хранит элементы «кадр | прерывание» в порядке наступления. Ёмкость считает только кадры.
//! * Брак ([`StreamDefect`], очередь полна) и прерывание ([`StreamInterruption`], поток закончился
//!   или сменился) — разные события: брак — кадр потерян при живом потоке, прерывание — конец
//!   эпохи, после которого идут кадры новой.
//! * Каждый кадр очереди возвращается камере явно: потребителем (через лизинг), остановкой приёма,
//!   прерыванием или отключением. Кадр, вынутый потребителем, — забота потребителя (решение 43).
//! * Ожидание ([`LosslessFrames::wait_next`]) не держит замок хаба: оно спит на `Condvar`.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use camera_contract::frame_passport::FrameSequence;
use serde::Serialize;

use super::deferred::Deferred;
use super::hub::StreamHub;
use super::{DefectReason, StreamDefect};
use crate::counters::StreamAccounting;
use crate::lease::RawFrameLease;

/// Сколько буферов камеры нужно потребителю «ни одного молча»: глубина очереди плюс кадры,
/// которые он держит вынутыми из очереди одновременно.
///
/// Пример: рекордер серий держит очередь на 8 кадров и 1 кадр у себя, пока тот пишется на диск —
/// `LosslessQueuePlan { queue_depth: 8, held_by_consumer: 1 }`, в пул идёт 9 буферов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LosslessQueuePlan {
    /// Сколько кадров максимум ждёт в очереди. Сверх этого кадр — брак (`QueueFull`).
    pub queue_depth: NonZeroUsize,
    /// Сколько кадров потребитель держит вынутыми из очереди (лизинг ещё не возвращён).
    /// Очередь их не считает, но камере они нужны как отдельные буферы.
    pub held_by_consumer: usize,
}

impl LosslessQueuePlan {
    /// Потребитель, который не держит кадры вне очереди (вынул — сразу вернул).
    pub const fn queue_only(queue_depth: NonZeroUsize) -> Self {
        Self {
            queue_depth,
            held_by_consumer: 0,
        }
    }

    /// Вклад потребителя в `PoolPlan::lossless`: очередь плюс удерживаемые кадры.
    fn pool_slots(self) -> usize {
        self.queue_depth.get().saturating_add(self.held_by_consumer)
    }
}

/// Почему поток прервался (что именно случилось с эпохой потребителя).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamInterruptionCause {
    /// Начат новый поток (`begin_stream`) поверх идущего: смена камеры или перезапуск сессии.
    StreamRestarted,
    /// Поток закончен (`end_stream`): новых кадров не будет, пока не начнут поток заново.
    StreamEnded,
    /// Показываемая эпоха заменена тёплой (`promote_standby`): камера сменилась без остановки.
    StandbyPromoted,
}

/// Событие «поток прерван»: всё, что было в очереди, отпущено камере, дальше идёт новая эпоха.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StreamInterruption {
    pub cause: StreamInterruptionCause,
    /// Кадры, которые лежали в очереди и были отпущены камере (кадры в руках потребителя не считаются).
    /// `None` — очередь была пуста.
    pub discarded: Option<DiscardedFrames>,
}

impl StreamInterruption {
    /// Сколько кадров очереди отпущено прерыванием.
    pub fn discarded_count(&self) -> usize {
        self.discarded.map_or(0, |discarded| discarded.count.get())
    }
}

/// Кадры очереди, отпущенные камере нетронутыми: потребитель их не получил.
///
/// Номера называет сама очередь, а не потребитель по счёту: кадр, чей ответ камеры опоздал, публикуется позже
/// соседа, а кадр, не дождавшийся ответа до конца потока, не публикуется вовсе, поэтому в отрезке номеров бывают
/// чужие кадры и `count` может быть меньше его длины.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiscardedFrames {
    pub count: NonZeroUsize,
    /// Наименьший номер среди отпущенных.
    pub first_sequence: FrameSequence,
    /// Наибольший номер среди отпущенных.
    pub last_sequence: FrameSequence,
}

impl DiscardedFrames {
    /// Прибавляет к уже отпущенным ещё один кадр.
    fn with_one_more(discarded: Option<Self>, sequence: FrameSequence) -> Self {
        match discarded {
            None => Self {
                count: NonZeroUsize::MIN,
                first_sequence: sequence,
                last_sequence: sequence,
            },
            Some(earlier) => Self {
                count: earlier.count.saturating_add(1),
                first_sequence: earlier.first_sequence.min(sequence),
                last_sequence: earlier.last_sequence.max(sequence),
            },
        }
    }
}

/// Ответ [`LosslessFrames::wait_next`].
#[derive(Debug)]
pub enum LosslessPoll {
    /// Следующий кадр очереди (FIFO). Лизинг надо вернуть явно.
    Frame(RawFrameLease),
    /// Поток прерван: упорядочено относительно кадров (всё до события — кадры старой эпохи).
    Interrupted(StreamInterruption),
    /// За время ожидания ничего не пришло.
    TimedOut,
    /// Приём выключен (не включали, выключили или выключили во время ожидания).
    NotReceiving,
}

/// Итог [`LosslessFrames::stop_receiving`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiveStopped {
    /// Сколько кадров лежало в очереди и возвращено камере нетронутыми.
    pub returned_unused: usize,
}

/// Идентификатор очереди в хабе. Не индекс: очереди отключаются, номера других не сдвигаются.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LosslessConsumerId(u64);

/// Элемент очереди потребителя.
enum QueueEntry {
    Frame(RawFrameLease),
    Interruption(StreamInterruption),
}

/// Очередь одного потребителя.
struct LosslessQueue {
    id: LosslessConsumerId,
    plan: LosslessQueuePlan,
    receiving: bool,
    entries: VecDeque<QueueEntry>,
    /// Сколько элементов-кадров в `entries` (прерывания ёмкость не занимают).
    queued_frames: usize,
    defects: Vec<StreamDefect>,
}

impl LosslessQueue {
    /// Отпускает кадры очереди камере; события прерывания остаются на своих местах.
    /// Возвращает, какие кадры отпущены.
    fn release_queued_frames(&mut self, deferred: &mut Deferred) -> Option<DiscardedFrames> {
        let mut released = None;
        for entry in std::mem::take(&mut self.entries) {
            match entry {
                QueueEntry::Frame(lease) => {
                    released = Some(DiscardedFrames::with_one_more(released, lease.passport().sequence));
                    deferred.release_unused_later(lease);
                }
                kept @ QueueEntry::Interruption(_) => self.entries.push_back(kept),
            }
        }
        self.queued_frames = 0;
        released
    }
}

/// Все очереди потребителей «ни одного молча» одного хаба.
#[derive(Default)]
pub(super) struct LosslessQueues {
    queues: Vec<LosslessQueue>,
    next_id: u64,
    /// Состояние очередей изменилось так, что ждущий `wait_next` должен перепроверить.
    waiters_need_wakeup: bool,
}

impl LosslessQueues {
    /// Подключает потребителя; приём выключен.
    pub(super) fn attach(&mut self, plan: LosslessQueuePlan) -> LosslessConsumerId {
        let id = LosslessConsumerId(self.next_id);
        self.next_id += 1;
        self.queues.push(LosslessQueue {
            id,
            plan,
            receiving: false,
            entries: VecDeque::new(),
            queued_frames: 0,
            defects: Vec::new(),
        });
        id
    }

    /// Отключает потребителя: очередь отпускается камере, из плана пула он уходит сам
    /// (план считается из подключённых очередей при следующем `begin_stream`).
    pub(super) fn detach(&mut self, id: LosslessConsumerId, deferred: &mut Deferred) {
        let Some(position) = self.queues.iter().position(|queue| queue.id == id) else {
            return;
        };
        let mut queue = self.queues.remove(position);
        queue.release_queued_frames(deferred);
        self.waiters_need_wakeup = true;
    }

    /// Включает приём. Повторное включение — no-op (очередь не трогается).
    pub(super) fn start_receiving(&mut self, id: LosslessConsumerId) {
        if let Some(queue) = self.queue_mut(id) {
            queue.receiving = true;
        }
    }

    /// Выключает приём и возвращает камере всё, что лежит в очереди. Нераспознанные потребителем
    /// события прерывания пропадают вместе с очередью: выключая приём, потребитель отказывается от потока.
    pub(super) fn stop_receiving(&mut self, id: LosslessConsumerId, deferred: &mut Deferred) -> ReceiveStopped {
        let Some(queue) = self.queue_mut(id) else {
            return ReceiveStopped { returned_unused: 0 };
        };
        let was_receiving = queue.receiving;
        queue.receiving = false;
        let returned_unused = queue
            .release_queued_frames(deferred)
            .map_or(0, |released| released.count.get());
        queue.entries.clear();
        if was_receiving {
            self.waiters_need_wakeup = true;
        }
        ReceiveStopped { returned_unused }
    }

    pub(super) fn is_receiving(&self, id: LosslessConsumerId) -> bool {
        self.queues.iter().any(|queue| queue.id == id && queue.receiving)
    }

    /// Раздаёт долю опубликованного кадра всем очередям с включённым приёмом:
    /// кадр либо встаёт в очередь, либо становится браком `QueueFull`.
    pub(super) fn offer(&mut self, lease: &RawFrameLease, accounting: &StreamAccounting, deferred: &mut Deferred) {
        let mut anything_changed = false;
        for queue in self.queues.iter_mut().filter(|queue| queue.receiving) {
            let share = lease.share();
            let passport = share.passport();
            let (sequence, sensor_timestamp) = (passport.sequence, passport.sensor_timestamp);
            if queue.queued_frames >= queue.plan.queue_depth.get() {
                StreamAccounting::bump(&accounting.lossless_defects);
                queue.defects.push(StreamDefect {
                    sequence,
                    sensor_timestamp,
                    camera_loss_before: share.camera_loss_before(),
                    reason: DefectReason::QueueFull,
                });
                deferred.release_unused_later(share);
            } else {
                StreamAccounting::bump(&accounting.lossless_frames_queued);
                queue.queued_frames += 1;
                queue.entries.push_back(QueueEntry::Frame(share));
                anything_changed = true;
            }
        }
        self.waiters_need_wakeup |= anything_changed;
    }

    /// Эпоха закончилась: кадры очередей отпущены камере. Очередям с включённым приёмом
    /// ставится событие прерывания (после него пойдут кадры новой эпохи).
    pub(super) fn interrupt_all(&mut self, cause: StreamInterruptionCause, deferred: &mut Deferred) {
        for queue in &mut self.queues {
            let discarded = queue.release_queued_frames(deferred);
            if !queue.receiving {
                continue;
            }
            queue
                .entries
                .push_back(QueueEntry::Interruption(StreamInterruption { cause, discarded }));
            self.waiters_need_wakeup = true;
        }
    }

    /// Отпускает кадры очередей без события: поток и так не шёл, прерывать нечего.
    pub(super) fn release_without_interruption(&mut self, deferred: &mut Deferred) {
        for queue in &mut self.queues {
            queue.release_queued_frames(deferred);
        }
    }

    /// Следующий элемент очереди без ожидания. `None` — приём идёт, но очередь пуста.
    pub(super) fn poll_next(&mut self, id: LosslessConsumerId) -> Option<LosslessPoll> {
        let Some(queue) = self.queue_mut(id).filter(|queue| queue.receiving) else {
            return Some(LosslessPoll::NotReceiving);
        };
        match queue.entries.pop_front()? {
            QueueEntry::Frame(lease) => {
                queue.queued_frames -= 1;
                Some(LosslessPoll::Frame(lease))
            }
            QueueEntry::Interruption(interruption) => Some(LosslessPoll::Interrupted(interruption)),
        }
    }

    pub(super) fn drain_defects(&mut self, id: LosslessConsumerId) -> Vec<StreamDefect> {
        self.queue_mut(id)
            .map(|queue| std::mem::take(&mut queue.defects))
            .unwrap_or_default()
    }

    /// Вклад всех подключённых очередей в `PoolPlan::lossless` (приём включён или нет: пул
    /// фиксируется на `begin_stream`, а приём может включиться в любой момент).
    pub(super) fn pool_slots(&self) -> usize {
        self.queues.iter().map(|queue| queue.plan.pool_slots()).sum()
    }

    /// Сколько кадров лежит во всех очередях сейчас.
    pub(super) fn queued_frames(&self) -> usize {
        self.queues.iter().map(|queue| queue.queued_frames).sum()
    }

    /// Нужно ли разбудить ждущих; флаг сбрасывается (зовёт хаб после операции под замком).
    pub(super) fn take_wakeup_request(&mut self) -> bool {
        std::mem::take(&mut self.waiters_need_wakeup)
    }

    fn queue_mut(&mut self, id: LosslessConsumerId) -> Option<&mut LosslessQueue> {
        self.queues.iter_mut().find(|queue| queue.id == id)
    }
}

/// Потребитель «ни одного молча»: каждый кадр либо в очереди, либо брак, а обрыв потока назван.
///
/// Подключается ДО `begin_stream`: пул растёт со следующей сессии потока. Приём выключен, пока
/// потребитель не позовёт [`start_receiving`](Self::start_receiving). Drop отключает потребителя:
/// очередь отпущена камере, из плана пула он уйдёт со следующего `begin_stream`. Лизинги,
/// которые потребитель уже вынул, он обязан вернуть сам.
pub struct LosslessFrames {
    hub: Arc<StreamHub>,
    id: LosslessConsumerId,
}

impl LosslessFrames {
    pub(super) fn attached(hub: Arc<StreamHub>, plan: LosslessQueuePlan) -> Self {
        let id = hub.with_state(|state, _| state.lossless.attach(plan));
        Self { hub, id }
    }

    /// Включает приём: с этого момента опубликованные кадры идут в очередь. Повторный вызов — no-op.
    pub fn start_receiving(&self) {
        self.hub.with_state(|state, _| state.lossless.start_receiving(self.id));
    }

    /// Выключает приём и возвращает камере всё, что лежит в очереди. Идемпотентно.
    pub fn stop_receiving(&self) -> ReceiveStopped {
        self.hub
            .with_state(|state, deferred| state.lossless.stop_receiving(self.id, deferred))
    }

    /// Идёт ли приём.
    pub fn is_receiving(&self) -> bool {
        self.hub.with_state(|state, _| state.lossless.is_receiving(self.id))
    }

    /// Следующий элемент очереди (кадр или прерывание), ожидая не дольше `timeout`.
    /// `Duration::ZERO` — проверка без ожидания. Ожидание спит на `Condvar` и не держит замок хаба.
    pub fn wait_next(&self, timeout: Duration) -> LosslessPoll {
        self.hub
            .wait_for(timeout, |state| state.lossless.poll_next(self.id))
            .unwrap_or(LosslessPoll::TimedOut)
    }

    /// События брака (`QueueFull`) с прошлого вызова.
    pub fn drain_defects(&self) -> Vec<StreamDefect> {
        self.hub.with_state(|state, _| state.lossless.drain_defects(self.id))
    }
}

impl Drop for LosslessFrames {
    fn drop(&mut self) {
        self.hub
            .with_state(|state, deferred| state.lossless.detach(self.id, deferred));
    }
}
