//! Выделение целей и пошаговое проявление снимка (`DevelopJob` / `PendingDevelop`) для `VulkanStillGpu`.

use std::collections::VecDeque;
use std::sync::Arc;

use camera_contract::geometry::{PixelRect, PixelSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::one_shot_queue::{OneShotSubmitter, SubmitError, SubmittedWork, WorkStatus};
use isp_model::params::IspParams;
use isp_vulkan::photo::{
    CleanedPhotoMosaic, DevelopCleanedRequest, DevelopRequest, DevelopTargets, DevelopedPhoto, PhotoDeveloper,
    PhotoError, RawCapture, RgbaReadback, SliceOutcome,
};
use still_contract::mirror::PixelFlip;
use still_contract::shot::StillRotation;

use super::super::gpu::DevelopProgress;
use super::VulkanStillSettings;
use super::workshop::{StillWorkshop, Ticket, TicketPoll};

/// Проявление в полёте.
pub(super) struct DevelopJob {
    /// Сколько полос ещё не записано.
    pub slices_left: usize,
    /// Отправленные полосы по порядку (их fence-ы подтверждаются по порядку записи).
    pub in_flight: VecDeque<SubmittedWork>,
    /// Сбой: полосы не отправляются, ждём завершения уже отправленных и сообщаем итог.
    pub failure: Option<String>,
}

impl DevelopJob {
    pub fn new(slice_count: usize) -> Self {
        Self {
            slices_left: slice_count,
            in_flight: VecDeque::new(),
            failure: None,
        }
    }
}

/// Источник данных отложенного проявления (пока мастерская выделяет цели).
pub(super) enum PendingDevelopSource {
    Raw {
        raw: RawCapture,
        crop: PixelRect,
    },
    Cleaned {
        cleaned: Arc<CleanedPhotoMosaic>,
        crop_in_valid: PixelRect,
    },
}

/// Проявление, чьи цели (картинка, копия для JPEG) выделяет мастерская: всё, что нужно для `begin_*_with_targets`.
pub(super) struct PendingDevelop {
    pub targets: Ticket<Result<DevelopTargets, PhotoError>>,
    pub source: PendingDevelopSource,
    pub params: IspParams,
    pub readback: RgbaReadback,
    pub rotation: StillRotation,
    pub flip: PixelFlip,
}

/// Владелец состояния активного проявления (`PhotoDeveloper` + мастерская целей).
pub(super) struct DevelopChannel {
    developer: PhotoDeveloper,
    job: Option<DevelopJob>,
    pending: Option<PendingDevelop>,
}

impl DevelopChannel {
    pub fn new(developer: PhotoDeveloper) -> Self {
        Self {
            developer,
            job: None,
            pending: None,
        }
    }

    pub fn in_flight(&self) -> bool {
        self.job.is_some() || self.pending.is_some()
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "единый вход проявления для сырого и очищенного пути"
    )]
    pub fn start(
        &mut self,
        context: &GpuContext,
        settings: VulkanStillSettings,
        workshop: Option<&Arc<StillWorkshop>>,
        source: PendingDevelopSource,
        params: &IspParams,
        image_size: PixelSize,
        readback: RgbaReadback,
        rotation: StillRotation,
        flip: PixelFlip,
    ) -> Result<(), String> {
        if self.in_flight() {
            return Err("проявление уже идёт".to_owned());
        }
        let Some(workshop) = workshop else {
            let start = match &source {
                PendingDevelopSource::Raw { raw, crop } => self
                    .developer
                    .begin(&DevelopRequest {
                        raw,
                        params,
                        crop: *crop,
                        readback,
                        rotation,
                        flip,
                    })
                    .map_err(|error| error.to_string())?,
                PendingDevelopSource::Cleaned { cleaned, crop_in_valid } => self
                    .developer
                    .begin_cleaned(&DevelopCleanedRequest {
                        cleaned,
                        params,
                        crop_in_valid: *crop_in_valid,
                        readback,
                        rotation,
                        flip,
                    })
                    .map_err(|error| error.to_string())?,
            };
            self.job = Some(DevelopJob::new(start.slice_count));
            return Ok(());
        };
        match &source {
            PendingDevelopSource::Raw { raw, crop } => self
                .developer
                .check_request(&DevelopRequest {
                    raw,
                    params,
                    crop: *crop,
                    readback,
                    rotation,
                    flip,
                })
                .map_err(|error| error.to_string())?,
            PendingDevelopSource::Cleaned { cleaned, crop_in_valid } => self
                .developer
                .check_cleaned_request(&DevelopCleanedRequest {
                    cleaned,
                    params,
                    crop_in_valid: *crop_in_valid,
                    readback,
                    rotation,
                    flip,
                })
                .map_err(|error| error.to_string())?,
        }
        let thumbnail = settings
            .photo
            .thumbnail_plan(image_size, rotation)
            .map_err(|error| error.to_string())?;
        let context = context.clone();
        let targets = workshop
            .submit("цели проявления", move || {
                DevelopTargets::allocate(&context, image_size, readback, thumbnail)
            })
            .map_err(|error| format!("цели проявления не заказаны: {error}"))?;
        self.pending = Some(PendingDevelop {
            targets,
            source,
            params: params.clone(),
            readback,
            rotation,
            flip,
        });
        Ok(())
    }

    pub fn advance(
        &mut self,
        submitter: &mut OneShotSubmitter,
        settings: VulkanStillSettings,
        max_new_slices: u32,
    ) -> DevelopProgress<DevelopedPhoto> {
        if let Some(pending) = self.pending.take()
            && let Some(progress) = self.begin_when_targets_ready(pending)
        {
            return progress;
        }
        let Some(mut job) = self.job.take() else {
            return DevelopProgress::Idle;
        };
        while let Some(work) = job.in_flight.front() {
            match submitter.poll(work) {
                WorkStatus::Completed(proof) => {
                    job.in_flight.pop_front();
                    if let Err(error) = self.developer.slice_completed(&proof) {
                        job.failure.get_or_insert_with(|| error.to_string());
                    }
                }
                WorkStatus::Pending => break,
                WorkStatus::Failed(failure) => {
                    return DevelopProgress::Lost(format!("опрос полосы: {failure:?}"));
                }
            }
        }
        let mut submitted_now = 0;
        while job.failure.is_none()
            && job.slices_left > 0
            && submitted_now < max_new_slices
            && job.in_flight.len() < settings.max_slices_in_flight
        {
            let mut outcome = None;
            let developer = &mut self.developer;
            let submitted = submitter.submit(Vec::new(), |command_buffer| {
                outcome = Some(developer.record_next_slice(command_buffer)?);
                Ok::<(), PhotoError>(())
            });
            match submitted {
                Ok(work) => {
                    if let Err(error) = self.developer.note_slice_submitted(&work) {
                        job.failure.get_or_insert_with(|| error.to_string());
                    }
                    job.in_flight.push_back(work);
                    job.slices_left = match outcome {
                        Some(SliceOutcome::Recorded { remaining }) => remaining,
                        Some(SliceOutcome::Finished) | None => 0,
                    };
                    tracing::debug!(target: crate::vulkan_backend::camera::still::LOG_TARGET, remaining = job.slices_left, "полоса проявления отправлена");
                    submitted_now += 1;
                }
                Err(SubmitError::CapacityExhausted { .. }) => break,
                Err(error) => {
                    job.failure = Some(format!("отправка полосы: {error}"));
                }
            }
        }
        if job.in_flight.is_empty() {
            if let Some(failure) = job.failure.take() {
                if let Err(error) = self.developer.cancel() {
                    tracing::warn!(target: crate::vulkan_backend::camera::still::LOG_TARGET, %error, "проявление не отменилось после сбоя");
                }
                return DevelopProgress::Failed(failure);
            }
            if job.slices_left == 0 {
                return match self.developer.finish() {
                    Ok(photo) => DevelopProgress::Done(photo),
                    Err(error) => DevelopProgress::Failed(error.to_string()),
                };
            }
        }
        self.job = Some(job);
        DevelopProgress::InFlight { submitted_now }
    }

    pub fn settle_after_idle(&mut self, submitter: &mut OneShotSubmitter) {
        if let Some(job) = self.job.take() {
            for work in job.in_flight {
                if let WorkStatus::Completed(proof) = submitter.poll(&work) {
                    drop(self.developer.slice_completed(&proof));
                }
            }
            if let Err(error) = self.developer.cancel() {
                tracing::warn!(target: crate::vulkan_backend::camera::still::LOG_TARGET, %error, "проявление не отменилось при остановке");
            }
        }
        self.pending = None;
    }

    pub fn clear_leaking(&mut self) {
        self.job = None;
        self.pending = None;
    }

    fn begin_when_targets_ready(&mut self, pending: PendingDevelop) -> Option<DevelopProgress<DevelopedPhoto>> {
        let targets = match pending.targets.poll() {
            TicketPoll::Pending => {
                self.pending = Some(pending);
                return Some(DevelopProgress::InFlight { submitted_now: 0 });
            }
            TicketPoll::Ready(Ok(targets)) => targets,
            TicketPoll::Ready(Err(error)) => {
                return Some(DevelopProgress::Failed(format!("цели проявления: {error}")));
            }
            TicketPoll::NoResult => {
                return Some(DevelopProgress::Failed(
                    "выделение целей проявления не дало результата".to_owned(),
                ));
            }
        };
        let started = match &pending.source {
            PendingDevelopSource::Raw { raw, crop } => self.developer.begin_with_targets(
                &DevelopRequest {
                    raw,
                    params: &pending.params,
                    crop: *crop,
                    readback: pending.readback,
                    rotation: pending.rotation,
                    flip: pending.flip,
                },
                targets,
            ),
            PendingDevelopSource::Cleaned { cleaned, crop_in_valid } => self.developer.begin_cleaned_with_targets(
                &DevelopCleanedRequest {
                    cleaned,
                    params: &pending.params,
                    crop_in_valid: *crop_in_valid,
                    readback: pending.readback,
                    rotation: pending.rotation,
                    flip: pending.flip,
                },
                targets,
            ),
        };
        match started {
            Ok(start) => {
                self.job = Some(DevelopJob::new(start.slice_count));
                None
            }
            Err(error) => Some(DevelopProgress::Failed(error.to_string())),
        }
    }
}
