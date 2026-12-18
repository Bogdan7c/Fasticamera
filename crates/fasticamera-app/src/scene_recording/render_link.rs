//! Связь службы сцены с рендером: команды границы и чтение ответов (E98, E99).
//!
//! Рендер отвечает не вызовом, а записью в свой статус (`RenderStatus::video_probe_commands`), поэтому связь
//! неблокирующая: «отправить» и «спросить, пришёл ли ответ» — разные вызовы, а срок ожидания держит вызывающий.
//! Так одну и ту же службу можно гонять и на настоящем потоке рендера, и на стенде, который двигают кадр за кадром.
//!
//! # Как не перепутать ответы разных сцен
//! В статусе лежит ПОСЛЕДНИЙ ответ о границе, он живёт между сценами. Поэтому каждая попытка границы получает свой
//! `SceneRequestId`, а ответ узнаётся по нему. У отказов номера нет (`Rejected`, `SceneStateMismatch`): их узнаём по
//! росту счётчика отказов относительно отметки, снятой до отправки.

use std::sync::Arc;

use camera_contract::frame_passport::FrameSequence;
use render_loop::viewfinder::{
    SceneMemoryResetEvent, SceneRequestId, SceneSecondaryResetEvent, VideoProbeCommand, VideoProbeCommandOutcome,
};
use thiserror::Error;

use crate::gpu_services::{RenderObservation, RenderStatusSource};
use crate::viewfinder_control::{ControlDelivery, RenderControl};

/// Команда не дошла до рендера.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RenderLinkError {
    #[error("рендер не принял команду: {0}")]
    NotDelivered(String),
    #[error("статуса рендера нет: ответ узнать нечем ({0})")]
    StatusUnavailable(String),
}

/// Отметка, снятая до отправки границы: по ней отличают ответ на эту команду от старых.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundaryTicket {
    pub request: SceneRequestId,
    /// Сколько отказов было в журнале команд до отправки.
    rejected_before: u64,
    /// Сколько ответов «не поддержано» было до отправки.
    unsupported_before: u64,
}

impl BoundaryTicket {
    /// Отметка для связи, у которой отказы считает не статус рендера (подделки тестов).
    pub fn with_rejections_before(request: SceneRequestId, rejected_before: u64) -> Self {
        Self {
            request,
            rejected_before,
            unsupported_before: 0,
        }
    }
}

/// Ответ рендера на границу.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundaryAnswer {
    /// Граница взведена: рендер сбросит память перед первым кадром ≥ `S`.
    Armed,
    /// Рендер уже принял кадр ≥ `S`: граница не взведена, нужен `S` дальше `last_processed`.
    AlreadyPast { last_processed: FrameSequence },
    /// Рендер отказал (видеопуть не взведён, идёт другая сцена, рендера нет).
    Refused { why: String },
}

/// Канал к рендеру для сцены.
pub trait SceneRenderLink: Send + Sync {
    /// Отправляет границу `from` под номером запроса `request`.
    fn submit_boundary(&self, request: SceneRequestId, from: FrameSequence) -> Result<BoundaryTicket, RenderLinkError>;

    /// Ответ на границу, если он уже пришёл (без ожидания).
    fn boundary_answer(&self, ticket: &BoundaryTicket) -> Option<BoundaryAnswer>;

    /// Сообщает рендеру о конце сцены (или об отмене не сработавшей границы).
    fn submit_finished(&self, request: SceneRequestId) -> Result<(), RenderLinkError>;

    /// Событие сброса памяти запроса `request`, если оно пришло (читается без ожидания и может вернуться
    /// повторно, пока лежит в статусе: службе хватает записать его один раз). Событие может не прийти вовсе
    /// (поток кончился до кадра ≥ `S`), поэтому закрытие сцены его не ждёт.
    fn memory_reset_event(&self, request: SceneRequestId) -> Option<SceneMemoryResetEvent>;

    /// Событие сброса памяти второй камеры (`Dual-Cam`) запроса `request`, если оно пришло: правила те же, что у
    /// [`Self::memory_reset_event`], но приходит оно отдельно и позже (первый кадр сцены второй камеры снят после
    /// первого кадра основной). Без второй камеры не придёт никогда.
    fn secondary_memory_reset_event(&self, request: SceneRequestId) -> Option<SceneSecondaryResetEvent>;
}

/// Настоящая связь: команды — ящик потока рендера, ответы — его статус.
pub struct RenderStatusLink {
    control: Arc<dyn RenderControl>,
    status: Arc<dyn RenderStatusSource>,
}

impl RenderStatusLink {
    pub fn new(control: Arc<dyn RenderControl>, status: Arc<dyn RenderStatusSource>) -> Self {
        Self { control, status }
    }

    fn deliver(&self, command: VideoProbeCommand) -> Result<(), RenderLinkError> {
        match self.control.video_probe(command) {
            ControlDelivery::Delivered => Ok(()),
            ControlDelivery::RenderGone => Err(RenderLinkError::NotDelivered("поток рендера завершён".to_owned())),
            ControlDelivery::RenderUnavailable { reason } => Err(RenderLinkError::NotDelivered(reason)),
        }
    }
}

impl SceneRenderLink for RenderStatusLink {
    fn submit_boundary(&self, request: SceneRequestId, from: FrameSequence) -> Result<BoundaryTicket, RenderLinkError> {
        // Отметка — ДО отправки: ответ, пришедший сразу, не должен стать «старым».
        let (rejected_before, unsupported_before) = match self.status.observe() {
            RenderObservation::Live { status, .. } => (
                status.video_probe_commands.rejected,
                status.video_probe_commands.unsupported,
            ),
            RenderObservation::Unavailable { reason } => return Err(RenderLinkError::StatusUnavailable(reason)),
        };
        self.deliver(VideoProbeCommand::SceneBoundary {
            request,
            from_sequence: from.0,
        })?;
        Ok(BoundaryTicket {
            request,
            rejected_before,
            unsupported_before,
        })
    }

    fn boundary_answer(&self, ticket: &BoundaryTicket) -> Option<BoundaryAnswer> {
        let RenderObservation::Live { status, .. } = self.status.observe() else {
            return Some(BoundaryAnswer::Refused {
                why: "статус рендера пропал".to_owned(),
            });
        };
        let log = &status.video_probe_commands;
        match log.last_scene_boundary.as_ref()? {
            VideoProbeCommandOutcome::SceneBoundaryArmed { request, .. } if *request == ticket.request => {
                Some(BoundaryAnswer::Armed)
            }
            VideoProbeCommandOutcome::SceneBoundaryAlreadyPast {
                request,
                last_processed,
            } if *request == ticket.request => Some(BoundaryAnswer::AlreadyPast {
                last_processed: FrameSequence(*last_processed),
            }),
            // Отказ без номера запроса: узнаём по росту счётчика отказов с момента отправки.
            VideoProbeCommandOutcome::Rejected { reason } if log.rejected > ticket.rejected_before => {
                Some(BoundaryAnswer::Refused { why: reason.clone() })
            }
            VideoProbeCommandOutcome::SceneStateMismatch(mismatch) if log.rejected > ticket.rejected_before => {
                Some(BoundaryAnswer::Refused {
                    why: format!("состояние сцены в рендере: {mismatch:?}"),
                })
            }
            VideoProbeCommandOutcome::Unsupported if log.unsupported > ticket.unsupported_before => {
                Some(BoundaryAnswer::Refused {
                    why: "видеопуть рендера не поддержан".to_owned(),
                })
            }
            // Ответ другого запроса или старый отказ: наш ещё не пришёл.
            _ => None,
        }
    }

    fn submit_finished(&self, request: SceneRequestId) -> Result<(), RenderLinkError> {
        self.deliver(VideoProbeCommand::SceneFinished { request })
    }

    fn memory_reset_event(&self, request: SceneRequestId) -> Option<SceneMemoryResetEvent> {
        let RenderObservation::Live { status, .. } = self.status.observe() else {
            return None;
        };
        status
            .video_probe_commands
            .last_scene_memory_reset
            .clone()
            .filter(|event| event.request == request)
    }

    fn secondary_memory_reset_event(&self, request: SceneRequestId) -> Option<SceneSecondaryResetEvent> {
        let RenderObservation::Live { status, .. } = self.status.observe() else {
            return None;
        };
        status
            .video_probe_commands
            .last_scene_secondary_memory_reset
            .clone()
            .filter(|event| event.request == request)
    }
}
