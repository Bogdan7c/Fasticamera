//! Затвор сборки REC: `CaptureService`, который пишет СЕРИЮ RAW вместо фото (решение DN20: фото в REC нет).
//!
//! # Как это ложится на контракт экрана
//! * `submit` НЕ блокирует (его зовёт поток рендера): заявка уходит рабочему [`BeginWorker`], ответ — сразу
//!   `Accepted`, либо `Rejected(Busy)` (идёт серия или прошлая заявка не закрыта), либо `Rejected(ServiceUnavailable)`;
//! * серия началась (первый кадр получен, каталог создан) → экрану `CaptureSecured` (затвор свободен: у серии
//!   нет «захвата», он наступает вместе со стартом);
//! * серия закончилась → `CaptureFinished`: `Saved` для «завершена» и «завершена с пропусками», иначе `Failed` с
//!   причиной; отказ начать серию → тот же `CaptureFinished(Failed)`;
//! * на каждую принятую заявку ровно ОДИН `CaptureFinished` (гарантия [`BeginWorker`]).
//!
//! # Почему конец серии ловит рабочий, а не `poll_completions`
//! `poll_completions` зовёт экран камеры на каждом кадре, но во время сценариев экран снят, и тик молчал бы.
//! Рабочий и так ждёт конец серии (`wait_idle`), поэтому доставка итога на нём не стоит ничего и не зависит от экрана.
//!
//! Длина серии берётся из настроек В МОМЕНТ нажатия (`SeriesLengthSource`), а не при сборке: владелец меняет её на ходу.

use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_screen::ScreenAction;
use camera_screen::shutter::{CaptureFailureReason, CaptureOutcome, ShotRequest, ShotRequestId};
use look_contract::LookRecipe;
use raw_series::{SeriesOrigin, SeriesOutcome};
use raw_series_recorder::{BeginOutcome, RegionPlan, SeriesRequest, SeriesResult, SeriesTarget, UnavailableReason};
use shell_contract::clock::MonotonicNanos;

use super::begin_worker::{BeginWorker, SeriesEnd, SeriesEvent, SeriesListener, SubmitRefusal};
use super::plate::describe_refusal;
use super::plate_presenter::{RefusalNotes, note_refusal};
use crate::camera_screen_capture::{
    CaptureCompletionSlot, CaptureService, EpochDelivery, SubmitOutcome, SubmitRejection,
};

const LOG_TARGET: &str = "fasticamera::series::shutter";

/// Откуда сервис берёт длину серии на момент нажатия.
pub trait SeriesLengthSource: Send + Sync {
    fn series_length(&self) -> Duration;
}

impl SeriesLengthSource for app_config::SettingsStore {
    fn series_length(&self) -> Duration {
        self.snapshot().settings.recorder.series_length.duration()
    }
}

/// Сервис затвора REC.
pub struct RawSeriesCaptureService {
    worker: Arc<BeginWorker>,
    length: Arc<dyn SeriesLengthSource>,
    completion_slot: Arc<CaptureCompletionSlot>,
    refusals: Arc<RefusalNotes>,
    /// Сколько заявок принято за процесс (читает монитор).
    accepted: Arc<std::sync::atomic::AtomicU64>,
}

impl RawSeriesCaptureService {
    /// Счётчик принятых заявок для монитора диагностики.
    pub fn accepted_counter(&self) -> Arc<std::sync::atomic::AtomicU64> {
        Arc::clone(&self.accepted)
    }

    pub fn new(
        worker: Arc<BeginWorker>,
        length: Arc<dyn SeriesLengthSource>,
        completion_slot: Arc<CaptureCompletionSlot>,
        refusals: Arc<RefusalNotes>,
    ) -> Self {
        Self {
            worker,
            length,
            completion_slot,
            refusals,
            accepted: Arc::default(),
        }
    }
}

impl CaptureService for RawSeriesCaptureService {
    fn submit(&self, request: ShotRequest, _look: LookRecipe, _now: MonotonicNanos) -> SubmitOutcome {
        let series_request = SeriesRequest {
            origin: SeriesOrigin::Shutter,
            target: SeriesTarget::ByDuration(self.length.series_length()),
            regions: RegionPlan::FullFrame,
        };
        // Эпоху экрана запоминаем сейчас: ответ, обещанный старому экрану, чужому не достанется.
        let listener = self.listener_for(request.request, self.completion_slot.current_epoch());
        match self.worker.try_submit(series_request, listener) {
            Ok(()) => {
                self.accepted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                SubmitOutcome::Accepted
            }
            Err(SubmitRefusal::Busy) => SubmitOutcome::Rejected(SubmitRejection::Busy),
            Err(SubmitRefusal::WorkerStopped) => SubmitOutcome::Rejected(SubmitRejection::ServiceUnavailable),
        }
    }
}

impl RawSeriesCaptureService {
    fn listener_for(&self, shot: ShotRequestId, epoch: u64) -> SeriesListener {
        let slot = Arc::clone(&self.completion_slot);
        let refusals = Arc::clone(&self.refusals);
        Box::new(move |event| {
            let action = match event {
                SeriesEvent::Started(_) => {
                    // Новая серия важнее причины прошлого отказа на плашке.
                    refusals.forget();
                    ScreenAction::CaptureSecured { request: shot }
                }
                SeriesEvent::Refused(outcome) => {
                    tracing::warn!(target: LOG_TARGET, reason = %describe_refusal(&outcome), "серия по затвору не началась");
                    note_refusal(&refusals, Instant::now(), &outcome);
                    finished(shot, CaptureOutcome::Failed(failure_of_refusal(&outcome)))
                }
                SeriesEvent::Ended(end) => finished(shot, outcome_of_end(&end)),
            };
            deliver(&slot, epoch, action);
        })
    }
}

fn finished(request: ShotRequestId, outcome: CaptureOutcome) -> ScreenAction {
    ScreenAction::CaptureFinished { request, outcome }
}

/// Доставка экрану; потерянный ответ не молчит (но и не роняет рабочего).
fn deliver(slot: &CaptureCompletionSlot, epoch: u64, action: ScreenAction) {
    let delivery = slot.deliver_in_epoch(epoch, action.clone());
    if delivery != EpochDelivery::Delivered {
        tracing::warn!(target: LOG_TARGET, ?delivery, ?action, "ответ экрану не доставлен");
    }
}

/// Какая причина провала по отказу начать серию (экран знает три).
pub(super) fn failure_of_refusal(outcome: &BeginOutcome) -> CaptureFailureReason {
    match outcome {
        BeginOutcome::NotEnoughSpace { .. } => CaptureFailureReason::Storage,
        BeginOutcome::Started(_) | BeginOutcome::Busy => CaptureFailureReason::Processing,
        BeginOutcome::Unavailable(reason) => match reason {
            UnavailableReason::StorageUnknown(_) | UnavailableReason::StorageFailed(_) => CaptureFailureReason::Storage,
            UnavailableReason::NoFrameArrived { .. }
            | UnavailableReason::StreamInterrupted(_)
            | UnavailableReason::ReceivingStopped
            | UnavailableReason::BufferUnreadable(_)
            | UnavailableReason::Cancelled => CaptureFailureReason::Camera,
            UnavailableReason::InvalidRequest(_)
            | UnavailableReason::RecorderStopped
            | UnavailableReason::RegionsRejected(_) => CaptureFailureReason::Processing,
        },
    }
}

/// Итог экрану по концу серии.
pub(super) fn outcome_of_end(end: &SeriesEnd) -> CaptureOutcome {
    let SeriesEnd::Closed(last) = end else {
        return CaptureOutcome::Failed(CaptureFailureReason::Processing);
    };
    match &last.result {
        SeriesResult::CloseFailed { .. } => CaptureOutcome::Failed(CaptureFailureReason::Storage),
        SeriesResult::Closed(summary) => match &summary.outcome {
            SeriesOutcome::Completed | SeriesOutcome::CompletedWithSkips => CaptureOutcome::Saved,
            SeriesOutcome::OutOfSpace | SeriesOutcome::WriteFailed { .. } => {
                CaptureOutcome::Failed(CaptureFailureReason::Storage)
            }
            SeriesOutcome::CameraInterrupted { .. } => CaptureOutcome::Failed(CaptureFailureReason::Camera),
            SeriesOutcome::Cancelled | SeriesOutcome::InProgress => {
                CaptureOutcome::Failed(CaptureFailureReason::Processing)
            }
        },
    }
}

/// Диагностика затвора REC для сценариев: режим `raw_series`, счёт принятых заявок, журнала запросов нет
/// (серия — не снимок; её следы — каталоги на накопителе).
pub struct RawSeriesMonitor {
    accepted: Arc<std::sync::atomic::AtomicU64>,
}

impl RawSeriesMonitor {
    pub fn new(accepted: Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self { accepted }
    }
}

impl crate::capture_backend::CaptureMonitor for RawSeriesMonitor {
    fn diagnostics(&self) -> crate::capture_backend::CaptureDiagnostics {
        crate::capture_backend::CaptureDiagnostics {
            mode: crate::capture_backend::CaptureMode::RawSeries,
            fake: None,
            real: None,
        }
    }

    fn journal(&self) -> Vec<ShotRequest> {
        Vec::new()
    }

    fn phases_after(&self, _cursor: crate::still_phase_log::PhaseCursor) -> crate::still_phase_log::PhaseBatch {
        crate::still_phase_log::PhaseBatch::default()
    }

    fn phase_cursor_now(&self) -> crate::still_phase_log::PhaseCursor {
        crate::still_phase_log::PhaseCursor::default()
    }

    fn frame_choices(&self) -> Vec<crate::still_choice_log::ChoiceEntry> {
        Vec::new()
    }

    fn flash_routes(&self) -> Vec<crate::still_capture_service::FlashRouteEntry> {
        Vec::new()
    }

    fn flash_reports(&self) -> Vec<camera_core::flash_status::FlashStillReport> {
        Vec::new()
    }

    fn accepted_total(&self) -> u64 {
        self.accepted.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "capture_service_tests.rs"]
mod tests;
