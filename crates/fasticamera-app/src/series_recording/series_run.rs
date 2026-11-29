//! Одна серия, начатая сценарием: заявка рабочему и опрос её событий на тиках маршрутизатора.
//!
//! Сценарий не блокируется (он ходит по тикам), поэтому события рабочего ([`SeriesEvent`]) складываются в общую
//! ячейку, а сценарий на каждом тике спрашивает [`SeriesRun::poll`]. Вход тот же, что у затвора (`BeginWorker`,
//! один рекордер), отличается только происхождение серии (`Scenario { name }`).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use raw_series::{SeriesId, SeriesOrigin};
use raw_series_recorder::{BeginOutcome, RegionPlan, SeriesRequest, SeriesTarget};

use super::begin_worker::{BeginWorker, SeriesEnd, SeriesEvent, SubmitRefusal};
use super::plate::describe_refusal;
use super::plate_presenter::{RefusalNotes, note_refusal};

/// Имя сценария в манифесте серии.
pub const SCENARIO_NAME: &str = "raw-series";

#[derive(Default)]
struct Shared {
    started: Option<SeriesId>,
    refusal: Option<BeginOutcome>,
    end: Option<SeriesEnd>,
}

/// Что видно на тике.
#[derive(Debug, Clone, PartialEq)]
pub enum RunPoll {
    /// Серия ещё не закончилась (`started` — известен ли уже её номер).
    Pending { started: Option<SeriesId> },
    /// Серию начать не удалось.
    Refused(BeginOutcome),
    /// Серия закончилась.
    Ended {
        series_id: Option<SeriesId>,
        end: SeriesEnd,
    },
}

/// Заявка в полёте.
pub struct SeriesRun {
    shared: Arc<Mutex<Shared>>,
}

/// Почему заявку не приняли (описание для отчёта).
pub fn describe_submit_refusal(refusal: SubmitRefusal) -> &'static str {
    match refusal {
        SubmitRefusal::Busy => "рекордер занят: идёт другая серия (затвор или прошлая заявка)",
        SubmitRefusal::WorkerStopped => "рабочий начала серий остановлен",
    }
}

impl SeriesRun {
    /// Ставит заявку; `Err` — не принята (`listener` не вызовется).
    pub fn submit(
        worker: &BeginWorker,
        refusals: Arc<RefusalNotes>,
        target: SeriesTarget,
        regions: RegionPlan,
    ) -> Result<Self, SubmitRefusal> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let sink = Arc::clone(&shared);
        let request = SeriesRequest {
            origin: SeriesOrigin::Scenario {
                name: SCENARIO_NAME.to_owned(),
            },
            target,
            regions,
        };
        worker.try_submit(
            request,
            Box::new(move |event| {
                let mut shared = sink.lock().unwrap_or_else(PoisonError::into_inner);
                match event {
                    SeriesEvent::Started(series_id) => {
                        refusals.forget();
                        shared.started = Some(series_id);
                    }
                    SeriesEvent::Refused(outcome) => {
                        tracing::warn!(target: "fasticamera::series", reason = %describe_refusal(&outcome), "серия сценария не началась");
                        note_refusal(&refusals, Instant::now(), &outcome);
                        shared.refusal = Some(outcome);
                    }
                    SeriesEvent::Ended(end) => shared.end = Some(end),
                }
            }),
        )?;
        Ok(Self { shared })
    }

    /// Что произошло с заявкой к этому тику.
    pub fn poll(&self) -> RunPoll {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(refusal) = &shared.refusal {
            return RunPoll::Refused(refusal.clone());
        }
        match &shared.end {
            Some(end) => RunPoll::Ended {
                series_id: shared.started.clone(),
                end: end.clone(),
            },
            None => RunPoll::Pending {
                started: shared.started.clone(),
            },
        }
    }
}
