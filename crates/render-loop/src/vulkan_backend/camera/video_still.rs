//! Неблокирующий захват кадра «фото во время записи видео» (`VD19` / A1) прямо из `VideoFastIsp`.
//!
//! # Архитектура
//! * При команде `VideoProbeCommand::CaptureVideoStill` не останавливает видеопоток, не переключает
//!   режим сенсора и не пропускает кадры кодера: берётся текущий живой выход [`VideoFastIsp`] (через
//!   `CameraPipelines::live_video_source`) в его `SampledRead(Fragment)` состоянии.
//! * `ImageCompositor` переносит содержимое `SampledImageView` в кэшированный [`ColorTarget`] формата
//!   `Rgba8Unorm` целевого видеоразрешения:
//!   - для `JPEG` результат асинхронно копируется в [`HostReadbackBuffer`] и после опроса fence
//!     запечатывается без блокировки потока рендера;
//!   - для `HEIF` результат копируется GPU-в-GPU в [`Rgba8StorageImage`] и через
//!     [`EncoderInputTarget::present_once`] уходит в `NativeSurface` HEIF-кодера без копирования на CPU.
//! * Опрос fence'ов (`poll`) выполняется на каждом пробуждении потока рендера (шаги видео, тик показа, снятие
//!   взвода) без ожидания GPU и не зависит от прихода нового кадра камеры. У каждого запроса ровно один ответ:
//!   кадр либо типизированный отказ (в том числе по сроку `JOB_DEADLINE` с названием этапа).

use std::time::{Duration, Instant};

use ash::vk;
use gpu_vulkan::color_target::{
    ColorTarget, ColorTargetDesc, ColorTargetFormat, ColorTargetPreviousUse, ContentOnPrepare,
};
use gpu_vulkan::compositor::{BackgroundColor, CompositeRequest, ImageCompositor, LogicalRect};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::encoder_input::{DetachProgress, EncoderAttachError, EncoderInputTarget, PresentOnceError};
use gpu_vulkan::host_readback::HostReadbackBuffer;
use gpu_vulkan::one_shot_queue::{CompletedWork, OneShotSubmitter, SubmitError, SubmittedWork, WorkStatus};
use gpu_vulkan::rgba8_image::Rgba8StorageImage;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::test_pattern::SurfaceTransform;
use shell_contract::surface::NativeSurface;

use super::pipelines::CameraPipelines;
use super::pipelines::video_chain::pictures::FullPictureAge;
use crate::viewfinder::{
    AwbFrameIdentity, StillResponder, VIDEO_STILL_REPLY_DEADLINE, VideoProbeCommandOutcome, VideoStillCaptureResult,
    VideoStillFormat, VideoStillKind, VideoStillRequest,
};

const LOG_TARGET: &str = "fasticamera::render::video_still";
const COMPOSITOR_SLOTS: usize = 1;
const SUBMITTER_CAPACITY: usize = 2;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_RETIRED_HEIF_TARGETS: usize = 4;
const JOB_DEADLINE: Duration = VIDEO_STILL_REPLY_DEADLINE;

/// Билет задания: когда приложение создало запрос и кому ответить. Ответ уходит РОВНО один раз (потом `responder`
/// пуст).
struct JobTicket {
    /// Начало отсчёта срока: момент создания запроса приложением ([`VideoStillRequest::requested_at`]).
    requested_at: Instant,
    /// `None` — ответ уже отправлен (в том числе отказом по сроку); задание лишь дорабатывает GPU-хвост и освобождает ресурсы.
    responder: Option<StillResponder>,
}

impl JobTicket {
    fn new(responder: StillResponder, requested_at: Instant) -> Self {
        Self {
            requested_at,
            responder: Some(responder),
        }
    }

    /// Отвечает, если ещё не отвечали. Ушедший получатель — не ошибка рендера.
    fn answer(&mut self, answer: Result<VideoStillCaptureResult, String>) {
        if let Some(responder) = self.responder.take() {
            let _ = responder.send(answer);
        }
    }

    /// Просрочено ли задание (ответ ещё не отправлен, а срок прошёл).
    fn is_overdue(&self, now: Instant, deadline: Duration) -> bool {
        self.responder.is_some() && now.saturating_duration_since(self.requested_at) >= deadline
    }
}

struct CachedTarget {
    extent: vk::Extent2D,
    compositor: ImageCompositor,
    color_target: ColorTarget,
    /// `ImageCompositor` держит дескриптор слота 0 привязанным от сабмита до подтверждения fence.
    compositor_slot_bound: bool,
}

enum ActiveJob {
    JpegReadback {
        work: SubmittedWork,
        buffer: HostReadbackBuffer,
        extent: vk::Extent2D,
        identity: AwbFrameIdentity,
        ticket: JobTicket,
    },
    HeifComposing {
        work: SubmittedWork,
        image: Rgba8StorageImage,
        surface: NativeSurface,
        extent: vk::Extent2D,
        identity: AwbFrameIdentity,
        ticket: JobTicket,
    },
    HeifPresenting {
        target: Box<EncoderInputTarget>,
        work: SubmittedWork,
        proof_of_present: Option<CompletedWork>,
        source_image: Option<Rgba8StorageImage>,
        _held_surface: Option<NativeSurface>,
        extent: vk::Extent2D,
        identity: AwbFrameIdentity,
        ticket: JobTicket,
    },
}

impl ActiveJob {
    fn ticket_mut(&mut self) -> &mut JobTicket {
        match self {
            Self::JpegReadback { ticket, .. }
            | Self::HeifComposing { ticket, .. }
            | Self::HeifPresenting { ticket, .. } => ticket,
        }
    }

    /// На каком этапе стоит задание (для отказа по сроку и диагностики): по нему сразу видно, что не двинулось.
    fn stage_label(&self) -> &'static str {
        match self {
            Self::JpegReadback { .. } => "чтение JPEG с GPU",
            Self::HeifComposing { .. } => "композиция HEIF на GPU",
            Self::HeifPresenting {
                proof_of_present: None, ..
            } => "копия HEIF в поверхность кодера",
            Self::HeifPresenting {
                proof_of_present: Some(_),
                ..
            } => "ожидание показа HEIF кодером",
        }
    }

    /// Просроченное задание получает типизированный отказ с названием этапа. GPU-работа при этом НЕ бросается:
    /// ресурсы, которые она читает, живут, пока `poll` не увидит её завершение (после — задание тихо доработает).
    fn expire_if_overdue(&mut self, now: Instant, deadline: Duration) {
        if !self.ticket_mut().is_overdue(now, deadline) {
            return;
        }
        let reason = format!(
            "видеофото не завершено за {} мс от запроса на стороне рендера: этап «{}»",
            deadline.as_millis(),
            self.stage_label()
        );
        self.ticket_mut().answer(Err(reason));
    }
}

struct RetiredHeifTarget {
    target: EncoderInputTarget,
    proof: CompletedWork,
    _held_surface: Option<NativeSurface>,
}

/// Почему захватчик закрывают раньше срока (для текста отказа задания в полёте).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StillAbortCause {
    /// Видеопуть снимается (стоп записи, перевзвод): цепочка, из которой читало фото, уходит.
    VideoPathTakenDown,
    /// Сессия камеры закрывается.
    SessionClosed,
}

impl StillAbortCause {
    pub(in crate::vulkan_backend::camera) fn reason(self) -> &'static str {
        match self {
            Self::VideoPathTakenDown => "видеопуть снят во время съёмки видеофото",
            Self::SessionClosed => "сессия камеры остановлена во время съёмки видеофото",
        }
    }
}

/// Асинхронный захватчик фото из активной видеоцепочки на потоке рендера.
pub(in crate::vulkan_backend::camera) struct VideoStillCapturer {
    context: GpuContext,
    submitter: OneShotSubmitter,
    cached: Option<CachedTarget>,
    active: Option<ActiveJob>,
    retired: Vec<RetiredHeifTarget>,
}

impl VideoStillCapturer {
    /// Создаёт очередь одноразовой работы для захвата фото из видеопотока.
    pub(super) fn new(context: &GpuContext) -> Result<Self, String> {
        let submitter = OneShotSubmitter::new(context, SUBMITTER_CAPACITY)
            .map_err(|error| format!("не удалось создать очередь видеофото: {error}"))?;
        Ok(Self {
            context: context.clone(),
            submitter,
            cached: None,
            active: None,
            retired: Vec::new(),
        })
    }

    /// Есть ли задание в полёте (его ещё опрашивать; цепочку-источник уничтожать нельзя).
    pub(super) fn has_job_in_flight(&self) -> bool {
        self.active.is_some()
    }

    /// Ставит в асинхронную очередь GPU захват текущего живого видеокадра.
    ///
    /// Каждый исход — типизированный ответ в канал запроса: принятый запрос отвечает позже (из `poll`), отказ — здесь.
    pub(super) fn start_capture(
        &mut self,
        pipelines: &CameraPipelines,
        last_identity: Option<AwbFrameIdentity>,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        let requested_at = request.requested_at();
        let VideoStillRequest { format, responder, .. } = request;
        if let Some(reason) = queue_wait_refusal(requested_at, Instant::now(), JOB_DEADLINE) {
            return reject_with(responder, &reason);
        }
        if self.active.is_some() {
            return reject_with(responder, "предыдущее фото во время записи ещё выполняется");
        }
        let Some((source, window)) = pipelines.live_video_source(FullPictureAge::AnyRecorded) else {
            return reject_with(responder, "живой видеокадр ISP ещё не готов");
        };
        let Some(identity) = last_identity else {
            return reject_with(responder, "метаданные живого кадра видео-ISP ещё не поступили");
        };
        let extent = window.content();
        if let Err(reason) = self.ensure_target(extent) {
            return reject_with(responder, &reason);
        }
        let Some(cached) = self.cached.as_mut() else {
            return reject_with(responder, "внутренняя ошибка кэша цели видеофото");
        };
        if cached.compositor_slot_bound {
            return reject_with(responder, "слот компоновщика видеофото ещё занят GPU");
        }

        match format {
            VideoStillFormat::Jpeg => {
                let byte_count = u64::from(extent.width) * u64::from(extent.height) * 4;
                let mut buffer = match HostReadbackBuffer::new(&self.context, byte_count) {
                    Ok(buf) => buf,
                    Err(error) => return reject_with(responder, &format!("буфер readback видеофото: {error}")),
                };
                let target = cached.color_target.pattern_target();
                let color_target = &cached.color_target;
                let compositor = &mut cached.compositor;
                let submit = self.submitter.submit(Vec::new(), |cb| {
                    color_target.record_prepare_for_render(
                        cb,
                        ColorTargetPreviousUse::NotUsedYet,
                        ContentOnPrepare::Discard,
                    )?;
                    compositor.record_windowed(
                        cb,
                        target,
                        &CompositeRequest {
                            source,
                            transform: SurfaceTransform::Identity,
                            destination: LogicalRect::covering(extent),
                            background: BackgroundColor::BLACK,
                            frame_slot: 0,
                        },
                        &window,
                    )?;
                    color_target.record_copy_to_host_readback(cb, ColorTargetPreviousUse::Rendered, &buffer)
                });
                match submit {
                    Ok(work) => {
                        cached.compositor_slot_bound = true;
                        buffer.mark_written_by(&work);
                        self.active = Some(ActiveJob::JpegReadback {
                            work,
                            buffer,
                            extent,
                            identity,
                            ticket: JobTicket::new(responder, requested_at),
                        });
                        VideoProbeCommandOutcome::Applied
                    }
                    Err(error) => handle_submit_error(error, responder),
                }
            }
            VideoStillFormat::Heif { surface } => {
                let image = match Rgba8StorageImage::new(&self.context, extent) {
                    Ok(img) => img,
                    Err(error) => return reject_with(responder, &format!("RGBA8-картинка HEIF видеофото: {error}")),
                };
                let target = cached.color_target.pattern_target();
                let color_target = &cached.color_target;
                let compositor = &mut cached.compositor;
                let submit = self.submitter.submit(Vec::new(), |cb| {
                    color_target.record_prepare_for_render(
                        cb,
                        ColorTargetPreviousUse::NotUsedYet,
                        ContentOnPrepare::Discard,
                    )?;
                    compositor.record_windowed(
                        cb,
                        target,
                        &CompositeRequest {
                            source,
                            transform: SurfaceTransform::Identity,
                            destination: LogicalRect::covering(extent),
                            background: BackgroundColor::BLACK,
                            frame_slot: 0,
                        },
                        &window,
                    )?;
                    color_target.record_copy_to_rgba8_storage(cb, ColorTargetPreviousUse::Rendered, &image)
                });
                match submit {
                    Ok(work) => {
                        cached.compositor_slot_bound = true;
                        self.active = Some(ActiveJob::HeifComposing {
                            work,
                            image,
                            surface,
                            extent,
                            identity,
                            ticket: JobTicket::new(responder, requested_at),
                        });
                        VideoProbeCommandOutcome::Applied
                    }
                    Err(error) => handle_submit_error(error, responder),
                }
            }
        }
    }

    /// Неблокирующий опрос текущего задания и отложенных swapchain HEIF. Зовётся на КАЖДОМ пробуждении потока
    /// рендера (шаги видео и тик показа), а не только когда освободился слот кольца: иначе задание, которому не
    /// пришёл ни один новый кадр, никто бы не двигал и приложение ждало бы до таймаута.
    pub(super) fn poll(&mut self) {
        self.poll_retired();
        let Some(mut job) = self.active.take() else {
            return;
        };
        job.expire_if_overdue(Instant::now(), JOB_DEADLINE);
        match job {
            ActiveJob::JpegReadback {
                work,
                buffer,
                extent,
                identity,
                mut ticket,
            } => match self.submitter.poll(&work) {
                WorkStatus::Pending => {
                    self.active = Some(ActiveJob::JpegReadback {
                        work,
                        buffer,
                        extent,
                        identity,
                        ticket,
                    });
                }
                WorkStatus::Completed(proof) => {
                    self.release_compositor_slot();
                    let result = match buffer.seal(&proof) {
                        Ok(sealed) => Ok(VideoStillCaptureResult {
                            kind: VideoStillKind::Jpeg,
                            width: extent.width,
                            height: extent.height,
                            rgba_bytes: sealed.bytes().to_vec(),
                            sensor_timestamp_nanos: identity.sensor_timestamp_nanos,
                            sequence: identity.sequence,
                        }),
                        Err(err) => Err(format!("не удалось запечатать буфер JPEG видеофото: {:?}", err.reason)),
                    };
                    ticket.answer(result);
                }
                WorkStatus::Failed(err) => {
                    self.release_compositor_slot();
                    ticket.answer(Err(format!("сбой GPU при чтении JPEG видеофото: {err:?}")));
                }
            },
            ActiveJob::HeifComposing {
                work,
                image,
                surface,
                extent,
                identity,
                mut ticket,
            } => match self.submitter.poll(&work) {
                WorkStatus::Pending => {
                    self.active = Some(ActiveJob::HeifComposing {
                        work,
                        image,
                        surface,
                        extent,
                        identity,
                        ticket,
                    });
                }
                WorkStatus::Completed(_) => {
                    self.release_compositor_slot();
                    if ticket.responder.is_none() {
                        // Срок вышел и отказ уже отправлен: кодер приложением брошен, показывать в него нечего.
                        drop((image, surface));
                        return;
                    }
                    let (presentation, held_surface) = presentation_for_encoder(surface);
                    let mut target = match EncoderInputTarget::attach(&self.context, presentation, extent) {
                        Ok(target) => target,
                        Err(EncoderAttachError { error, .. }) => {
                            drop(held_surface);
                            ticket.answer(Err(format!("attach поверхности HEIF видеофото: {error}")));
                            return;
                        }
                    };
                    match target.present_once(&mut self.submitter, &image) {
                        Ok(present_work) => {
                            self.active = Some(ActiveJob::HeifPresenting {
                                target: Box::new(target),
                                work: present_work,
                                proof_of_present: None,
                                source_image: Some(image),
                                _held_surface: held_surface,
                                extent,
                                identity,
                                ticket,
                            });
                        }
                        Err(PresentOnceError::NotSubmitted(error)) => {
                            let _ = target.try_detach_unpresented();
                            drop(held_surface);
                            ticket.answer(Err(format!("показ HEIF видеофото не начат: {error}")));
                        }
                        Err(PresentOnceError::SubmittedButNotPresented(sent)) => {
                            let _ = sent.work;
                            ticket.answer(Err(format!("показ HEIF видеофото сорвался: {}", sent.error)));
                        }
                    }
                }
                WorkStatus::Failed(err) => {
                    self.release_compositor_slot();
                    ticket.answer(Err(format!("сбой GPU при композиции HEIF видеофото: {err:?}")));
                }
            },
            ActiveJob::HeifPresenting {
                target,
                work,
                proof_of_present,
                source_image,
                _held_surface: held_surface,
                extent,
                identity,
                mut ticket,
            } => {
                let proof = match proof_of_present {
                    Some(proof) => {
                        drop(source_image);
                        proof
                    }
                    None => match self.submitter.poll(&work) {
                        WorkStatus::Pending => {
                            self.active = Some(ActiveJob::HeifPresenting {
                                target,
                                work,
                                proof_of_present: None,
                                source_image,
                                _held_surface: held_surface,
                                extent,
                                identity,
                                ticket,
                            });
                            return;
                        }
                        WorkStatus::Completed(proof) => {
                            drop(source_image);
                            proof
                        }
                        WorkStatus::Failed(err) => {
                            drop(source_image);
                            drop(target);
                            drop(held_surface);
                            ticket.answer(Err(format!("сбой копии HEIF видеофото: {err:?}")));
                            return;
                        }
                    },
                };
                match (*target).try_detach(&proof) {
                    Ok(DetachProgress::Detached(_surface)) => {
                        drop(held_surface);
                        ticket.answer(Ok(VideoStillCaptureResult {
                            kind: VideoStillKind::Heif,
                            width: extent.width,
                            height: extent.height,
                            rgba_bytes: Vec::new(),
                            sensor_timestamp_nanos: identity.sensor_timestamp_nanos,
                            sequence: identity.sequence,
                        }));
                    }
                    Ok(DetachProgress::PresentsPending(target)) if ticket.responder.is_none() => {
                        // Срок вышел, ответ-отказ уже ушёл: показ кодером не ждём на слоте задания — цель доживает
                        // в отложенных, новое фото не блокируется.
                        self.retire_heif_target(RetiredHeifTarget {
                            target: *target,
                            proof,
                            _held_surface: held_surface,
                        });
                    }
                    Ok(DetachProgress::PresentsPending(target)) => {
                        self.active = Some(ActiveJob::HeifPresenting {
                            target,
                            work,
                            proof_of_present: Some(proof),
                            source_image: None,
                            _held_surface: held_surface,
                            extent,
                            identity,
                            ticket,
                        });
                    }
                    Ok(DetachProgress::DeviceWideWaitRequired(target)) => {
                        self.retire_heif_target(RetiredHeifTarget {
                            target: *target,
                            proof,
                            _held_surface: held_surface,
                        });
                        ticket.answer(Ok(VideoStillCaptureResult {
                            kind: VideoStillKind::Heif,
                            width: extent.width,
                            height: extent.height,
                            rgba_bytes: Vec::new(),
                            sensor_timestamp_nanos: identity.sensor_timestamp_nanos,
                            sequence: identity.sequence,
                        }));
                    }
                    Err(err) => {
                        drop(held_surface);
                        ticket.answer(Err(format!("разбор поверхности HEIF видеофото: {err}")));
                    }
                }
            }
        }
    }

    /// Освобождает незавершённую работу при закрытии захватчика (снятие видеопути или остановка сессии): задание в
    /// полёте получает типизированный отказ `cause`. `gpu_idle` — GPU закончил все сабмиты, иначе объекты GPU
    /// намеренно оставляются в учтённой утечке.
    pub(super) fn shutdown(mut self, gpu_idle: bool, cause: StillAbortCause) {
        let drained = self.submitter.drain(SHUTDOWN_DRAIN_TIMEOUT).is_ok();
        if let Some(mut job) = self.active.take() {
            job.ticket_mut().answer(Err(cause.reason().to_owned()));
            if let ActiveJob::HeifPresenting { target, .. } = job
                && (!gpu_idle || !drained)
            {
                std::mem::forget(target);
            }
        }
        if !gpu_idle || !drained {
            tracing::warn!(target: LOG_TARGET, "GPU занят при остановке VideoStillCapturer: отложенные цели забыты");
            std::mem::forget(self.retired);
        } else {
            for retired in self.retired.drain(..) {
                let _ = retired.target.detach(&retired.proof);
            }
        }
    }

    fn ensure_target(&mut self, extent: vk::Extent2D) -> Result<(), String> {
        if let Some(cached) = self.cached.as_ref()
            && cached.extent == extent
        {
            return Ok(());
        }
        let compositor = ImageCompositor::new(
            &self.context,
            ColorTargetFormat::Rgba8Unorm.vk_format(),
            COMPOSITOR_SLOTS,
        )
        .map_err(|error| format!("не удалось создать ImageCompositor видеофото: {error}"))?;
        let color_target = ColorTarget::new(
            &self.context,
            &ColorTargetDesc {
                extent,
                format: ColorTargetFormat::Rgba8Unorm,
                label: "video-still-capture",
            },
        )
        .map_err(|error| format!("не удалось создать ColorTarget видеофото: {error}"))?;
        self.cached = Some(CachedTarget {
            extent,
            compositor,
            color_target,
            compositor_slot_bound: false,
        });
        Ok(())
    }

    fn release_compositor_slot(&mut self) {
        if let Some(cached) = self.cached.as_mut()
            && cached.compositor_slot_bound
        {
            if let Err(error) = cached.compositor.release_slot_after_fence(0) {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка освобождения слота ImageCompositor видеофото");
            }
            cached.compositor_slot_bound = false;
        }
    }

    fn poll_retired(&mut self) {
        let mut still_pending = Vec::with_capacity(self.retired.len());
        for retired in self.retired.drain(..) {
            match retired.target.try_detach(&retired.proof) {
                Ok(DetachProgress::Detached(_)) | Err(_) => {}
                Ok(DetachProgress::PresentsPending(target) | DetachProgress::DeviceWideWaitRequired(target)) => {
                    still_pending.push(RetiredHeifTarget {
                        target: *target,
                        proof: retired.proof,
                        _held_surface: retired._held_surface,
                    });
                }
            }
        }
        self.retired = still_pending;
    }

    fn retire_heif_target(&mut self, retired: RetiredHeifTarget) {
        if self.retired.len() >= MAX_RETIRED_HEIF_TARGETS {
            let overflow = self.retired.remove(0);
            std::mem::forget(overflow);
        }
        self.retired.push(retired);
    }
}

/// Отказ командам, которые пролежали в очереди потока рендера весь срок: GPU-работу на них не тратим, приложение
/// получает причину («рендер не успевал брать команды»), а не молчание до собственного таймаута.
fn queue_wait_refusal(requested_at: Instant, now: Instant, deadline: Duration) -> Option<String> {
    let waited = now.saturating_duration_since(requested_at);
    (waited >= deadline).then(|| {
        format!(
            "видеофото не взято в работу: команда ждала в очереди потока рендера {} мс при сроке {} мс (поток рендера занят)",
            waited.as_millis(),
            deadline.as_millis()
        )
    })
}

fn reject_with(responder: StillResponder, reason: &str) -> VideoProbeCommandOutcome {
    let _ = responder.send(Err(reason.to_owned()));
    VideoProbeCommandOutcome::Rejected {
        reason: reason.to_owned(),
    }
}

fn handle_submit_error(
    error: SubmitError<gpu_vulkan::error::GpuError>,
    responder: StillResponder,
) -> VideoProbeCommandOutcome {
    reject_with(responder, &format!("ошибка постановки видеофото на GPU: {error}"))
}

#[cfg(target_os = "android")]
fn presentation_for_encoder(surface: NativeSurface) -> (PresentationSurface, Option<NativeSurface>) {
    (PresentationSurface::Android(surface), None)
}

#[cfg(not(target_os = "android"))]
fn presentation_for_encoder(surface: NativeSurface) -> (PresentationSurface, Option<NativeSurface>) {
    (PresentationSurface::Headless, Some(surface))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn ticket() -> (JobTicket, mpsc::Receiver<Result<VideoStillCaptureResult, String>>) {
        let (sender, receiver) = mpsc::sync_channel(1);
        (JobTicket::new(StillResponder::new(sender), Instant::now()), receiver)
    }

    /// Срок считается от старта задания; пока ответ не отправлен — задание может просрочиться.
    #[test]
    fn a_job_is_overdue_only_after_its_deadline_and_only_while_unanswered() {
        let (mut job, _receiver) = ticket();
        let started = job.requested_at;
        assert!(!job.is_overdue(started + JOB_DEADLINE - Duration::from_millis(1), JOB_DEADLINE));
        assert!(job.is_overdue(started + JOB_DEADLINE, JOB_DEADLINE));
        job.answer(Err("отказ".to_owned()));
        assert!(
            !job.is_overdue(started + JOB_DEADLINE * 10, JOB_DEADLINE),
            "уже отвеченное задание повторно не просрочивается: отказ по сроку ушёл бы вторым ответом"
        );
    }

    /// Ровно один ответ на запрос: второй `answer` не доходит до получателя.
    #[test]
    fn a_job_answers_exactly_once() {
        let (mut job, receiver) = ticket();
        job.answer(Err("первый".to_owned()));
        job.answer(Err("второй".to_owned()));
        assert_eq!(receiver.try_recv().expect("первый ответ"), Err("первый".to_owned()));
        assert!(matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }

    /// Команда, пролежавшая в очереди весь срок, отказывается при взятии с причиной «ждала в очереди».
    #[test]
    fn a_request_that_waited_out_its_deadline_in_the_queue_is_refused_with_the_queue_wait() {
        let created = Instant::now();
        assert_eq!(
            queue_wait_refusal(created, created + JOB_DEADLINE - Duration::from_millis(1), JOB_DEADLINE),
            None
        );
        let reason = queue_wait_refusal(
            created,
            created + JOB_DEADLINE + Duration::from_millis(250),
            JOB_DEADLINE,
        )
        .expect("просроченная в очереди команда отклоняется");
        assert!(reason.contains("3250 мс") && reason.contains("очереди"), "{reason}");
    }

    /// Срок задания считается от создания запроса приложением: задание с давним запросом просрочено сразу.
    #[test]
    fn the_job_deadline_counts_from_the_request_not_from_the_start_of_gpu_work() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let requested_at = Instant::now() - JOB_DEADLINE - Duration::from_millis(10);
        let job = JobTicket::new(StillResponder::new(sender), requested_at);
        assert!(job.is_overdue(Instant::now(), JOB_DEADLINE));
    }

    /// Рендер ждёт меньше приложения: иначе приложение скажет «таймаут» раньше, чем рендер назовёт этап.
    #[test]
    fn the_render_deadline_is_shorter_than_the_apps_five_second_wait() {
        assert!(JOB_DEADLINE < Duration::from_secs(5));
    }
}
