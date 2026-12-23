//! Состояние хаба под замком: эпоха, ожидающие пары, ячейки потребителей.
//!
//! Все методы тут — «решения под замком»: они ничего не возвращают камере сами, а складывают
//! возвраты в [`Deferred`]. Спаривание — в `pairing.rs`, раздача — в `publish.rs`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureDetails, FrameSequence, StreamPassport};
use camera_contract::raw_format::RawFormat;
use camera_contract::raw_metadata::FullCaptureResultHandle;
use shell_contract::sync_fence::GpuWaitFence;

use super::camera_loss_watch::CameraLossWatch;
use super::deferred::Deferred;
use super::discard::discard_cause_of;
use super::lossless::{LosslessQueues, StreamInterruptionCause};
use super::standby::StandbyEpochs;
use super::viewfinder_cell::{PrimingAfterFlush, ViewfinderCell};
use super::{StreamEpoch, StreamStart};
use crate::config::RawFrameStreamConfig;
use crate::counters::{CameraLossBeforeFrame, StreamAccounting};
use crate::cpu_read::{CpuRead, CpuReadWanted};
use crate::lease::RawFrameLease;
use crate::pool::{PoolPlan, ReaderPool};
use crate::producer_frame::ProducerFrame;

/// Кадр, ждущий результат с той же меткой.
pub(super) struct PendingFrame {
    pub(super) sequence: FrameSequence,
    pub(super) sensor_timestamp: SensorTimestamp,
    pub(super) acquire_fence: GpuWaitFence,
    /// Потери камеры перед этим кадром (решено при приёме, уходит в лизинг).
    pub(super) camera_loss_before: CameraLossBeforeFrame,
    pub(super) frame: Box<dyn ProducerFrame>,
    pub(super) arrived_at: Instant,
}

/// Результат, пришедший раньше своего кадра. Метка всегда есть (без неё не буферизуем).
pub(super) struct BufferedResult {
    pub(super) sensor_timestamp: SensorTimestamp,
    pub(super) details: FrameCaptureDetails,
    /// Ручка полного ответа камеры (сцена, E97); `None`, пока копия не включена. Едет рядом с `details`,
    /// а не внутри: `FrameCaptureDetails` остаётся `Copy`.
    pub(super) full_result: Option<FullCaptureResultHandle>,
}

pub(super) struct HubState {
    pub(super) config: RawFrameStreamConfig,
    pub(super) accounting: Arc<StreamAccounting>,
    /// Показываемая эпоха (после обмена с тёплой может быть меньше `last_issued_epoch`).
    pub(super) epoch: StreamEpoch,
    /// Последний выданный номер эпохи (показываемой или тёплой): общий монотонный счётчик.
    pub(super) last_issued_epoch: u64,
    /// Тёплые эпохи (см. `standby.rs`).
    pub(super) standby: StandbyEpochs,
    /// Между `begin_stream` и `end_stream`. До первого начала и после конца — false.
    pub(super) active: bool,
    pub(super) passport: Option<Arc<StreamPassport>>,
    /// Пул reader-а показываемой эпохи: уходит в каждый лизинг (`RawFrameLease::reader_pool`).
    pub(super) reader_pool: Option<ReaderPool>,
    /// Счётчик последовательности на всю жизнь хаба (не обнуляется при смене эпохи):
    /// номера кадров разных эпох не пересекаются, по ним видно порядок и пропуски.
    pub(super) next_sequence: u64,
    /// В порядке прибытия (старейший спереди).
    pub(super) pending: VecDeque<PendingFrame>,
    /// В порядке прибытия; вытесняется старейший.
    pub(super) buffered_results: VecDeque<BufferedResult>,
    /// Ячейка видоискателя с действующей политикой (`LatestWins` или буфер с запасом).
    pub(super) viewfinder: ViewfinderCell,
    /// Кадр с этой меткой при публикации уйдёт из ячейки видоискателя переполнением: так его потерял телефон
    /// (пошаговый прогон на ПК, E51). Метки кадров не повторяются, поэтому несбывшееся ожидание безвредно.
    #[cfg(not(target_os = "android"))]
    pub(super) phone_overflow: Option<SensorTimestamp>,
    /// По возрастанию `sequence` (старейший спереди).
    pub(super) ring: VecDeque<RawFrameLease>,
    pub(super) ring_capacity: usize,
    /// Очереди потребителей «ни одного молча» (см. `lossless.rs`).
    pub(super) lossless: LosslessQueues,
    /// Опора темпа показываемой эпохи для счёта потерь камеры (см. `camera_loss_watch.rs`).
    pub(super) camera_loss_watch: CameraLossWatch,
    /// Желание «читать кадры процессором»: решается в ответе каждого `begin_stream` (см. `cpu_read.rs`).
    pub(super) cpu_read_wanted: CpuReadWanted,
    /// Решение о чтении процессором, с которым начата ПОКАЗЫВАЕМАЯ эпоха (то, что вернул её `begin_stream`; у
    /// эпохи, ставшей показываемой обменом с тёплой, — решение её собственного `begin_standby_stream`). Нужно
    /// владельцу потока, чтобы узнать, собран ли идущий поток с тем, чего он хочет сейчас (E100).
    pub(super) shown_cpu_read: CpuRead,
}

/// Размер одного RAW-кадра в байтах для расчёта бюджета кольца.
/// RAW10 упакован 4 пикселя в 5 байт (ширина*высота*5/4); RAW16 — 2 байта на пиксель.
fn frame_bytes(passport: &StreamPassport) -> u64 {
    let pixels = passport.buffer_size.pixel_count();
    match passport.raw_format {
        RawFormat::Raw10 => pixels.saturating_mul(5) / 4,
        RawFormat::Raw16 => pixels.saturating_mul(2),
    }
}

impl HubState {
    pub(super) fn new(config: RawFrameStreamConfig, accounting: Arc<StreamAccounting>) -> Self {
        Self {
            viewfinder: ViewfinderCell::new(config.viewfinder_pacing, config.viewfinder_jitter_buffer),
            config,
            accounting,
            epoch: StreamEpoch(0),
            last_issued_epoch: 0,
            standby: StandbyEpochs::default(),
            active: false,
            passport: None,
            reader_pool: None,
            next_sequence: 0,
            pending: VecDeque::new(),
            buffered_results: VecDeque::new(),
            ring: VecDeque::new(),
            ring_capacity: 0,
            #[cfg(not(target_os = "android"))]
            phone_overflow: None,
            lossless: LosslessQueues::default(),
            camera_loss_watch: CameraLossWatch::default(),
            cpu_read_wanted: CpuReadWanted::default(),
            shown_cpu_read: CpuRead::default(),
        }
    }

    /// Принимаем ли мы события этой эпохи.
    pub(super) fn accepts(&self, epoch: StreamEpoch) -> bool {
        self.active && self.epoch == epoch
    }

    pub(super) fn begin_stream(&mut self, passport: Arc<StreamPassport>, deferred: &mut Deferred) -> StreamStart {
        self.release_everything(
            PrimingAfterFlush::Refill,
            StreamInterruptionCause::StreamRestarted,
            deferred,
        );
        self.epoch = self.allocate_epoch();
        self.active = true;
        self.ring_capacity = self.ring_capacity_for(&passport);
        self.passport = Some(passport);
        let pool = self.pool_plan_for(self.ring_capacity);
        // Очередь видеопути не глубже пула, с которым начат поток: глубина фиксируется вместе с ним.
        self.viewfinder
            .set_every_frame_capacity(usize::try_from(self.config.every_frame_queue_cells()).unwrap_or(usize::MAX));
        self.reader_pool = Some(ReaderPool::of_plan(self.epoch, &pool));
        let cpu_read = CpuRead::decided_for(self.cpu_read_wanted);
        self.shown_cpu_read = cpu_read;
        StreamStart {
            epoch: self.epoch,
            pool,
            cpu_read,
        }
    }

    /// Выдаёт следующий номер эпохи из общего счётчика (показываемые и тёплые не пересекаются).
    pub(super) fn allocate_epoch(&mut self) -> StreamEpoch {
        self.last_issued_epoch += 1;
        StreamEpoch(self.last_issued_epoch)
    }

    pub(super) fn end_stream(&mut self, epoch: StreamEpoch, deferred: &mut Deferred) {
        if !self.accepts(epoch) {
            return;
        }
        self.release_everything(
            PrimingAfterFlush::Refill,
            StreamInterruptionCause::StreamEnded,
            deferred,
        );
        self.active = false;
        self.ring_capacity = 0;
    }

    /// Сколько кадров вместит кольцо: `min(бюджет / размер кадра, потолок)`.
    pub(super) fn ring_capacity_for(&self, passport: &StreamPassport) -> usize {
        let bytes_per_frame = frame_bytes(passport);
        if bytes_per_frame == 0 {
            return 0;
        }
        let by_budget = self.config.snapshot_ring_budget_bytes / bytes_per_frame;
        let capped = by_budget.min(u64::from(self.config.snapshot_ring_max_frames));
        // Потолок — u32, так что значение всегда влезает; saturating на всякий случай.
        usize::try_from(capped).unwrap_or(usize::MAX)
    }

    /// План пула при данной ёмкости кольца (для показываемой и для тёплой эпохи одинаково).
    pub(super) fn pool_plan_for(&self, ring_capacity: usize) -> PoolPlan {
        let lossless_total = self.lossless.pool_slots();
        PoolPlan {
            viewfinder: self.config.viewfinder_pool_cells(),
            pending_pairs: self.config.max_pending_frames,
            snapshot_ring: u32::try_from(ring_capacity).unwrap_or(u32::MAX),
            // Удержания снимков нужны только при включённом кольце.
            snapshot_capture_holds: if ring_capacity == 0 {
                0
            } else {
                self.config.snapshot_capture_holds
            },
            lossless: u32::try_from(lossless_total).unwrap_or(u32::MAX),
            slack: self.config.pool_slack,
            video_look_ahead: self.config.video_look_ahead_frames,
            video_in_flight: self.config.video_in_flight_frames,
            video_queue: self
                .config
                .every_frame_queue_cells()
                .saturating_sub(self.config.viewfinder_jitter_buffer.max_queued.max(1)),
        }
    }

    /// Отпускает всё, что держит поток: ожидающие кадры, результаты, ячейку, кольцо, очереди.
    ///
    /// `priming` — набирает ли буфер видоискателя запас заново (конец потока) или сохраняет его (обмен ролей).
    /// `cause` — как назвать прерывание для потребителей «ни одного молча»; им оно сообщается,
    /// только если поток действительно шёл (`active`), иначе отпускать и сообщать нечего.
    pub(super) fn release_everything(
        &mut self,
        priming: PrimingAfterFlush,
        cause: StreamInterruptionCause,
        deferred: &mut Deferred,
    ) {
        for pending in self.pending.drain(..) {
            StreamAccounting::bump(&self.accounting.frames_missing_meta_stopped);
            deferred.return_untouched_later(pending.frame);
        }
        for _ in self.buffered_results.drain(..) {
            StreamAccounting::bump(&self.accounting.results_unpaired);
        }
        // Кадры очереди, которые рендер не забрал, называются в журнале по той же причине, что и прерывание потока.
        self.viewfinder
            .flush_with(priming, discard_cause_of(cause), &self.accounting, deferred);
        for lease in self.ring.drain(..) {
            deferred.release_unused_later(lease);
        }
        if self.active {
            self.lossless.interrupt_all(cause, deferred);
        } else {
            self.lossless.release_without_interruption(deferred);
        }
    }
}
