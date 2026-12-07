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
//! * Опрос fence'ов (`poll`) выполняется на каждом слоте в `collect_slot` без ожидания GPU.

use std::sync::mpsc;
use std::time::Duration;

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
use crate::viewfinder::{
    AwbFrameIdentity, VideoProbeCommandOutcome, VideoStillCaptureResult, VideoStillFormat, VideoStillKind,
    VideoStillRequest,
};

const LOG_TARGET: &str = "fasticamera::render::video_still";
const COMPOSITOR_SLOTS: usize = 1;
const SUBMITTER_CAPACITY: usize = 2;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_RETIRED_HEIF_TARGETS: usize = 4;

type StillResponder = mpsc::SyncSender<Result<VideoStillCaptureResult, String>>;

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
        responder: StillResponder,
    },
    HeifComposing {
        work: SubmittedWork,
        image: Rgba8StorageImage,
        surface: NativeSurface,
        extent: vk::Extent2D,
        identity: AwbFrameIdentity,
        responder: StillResponder,
    },
    HeifPresenting {
        target: Box<EncoderInputTarget>,
        work: SubmittedWork,
        proof_of_present: Option<CompletedWork>,
        source_image: Option<Rgba8StorageImage>,
        _held_surface: Option<NativeSurface>,
        extent: vk::Extent2D,
        identity: AwbFrameIdentity,
        responder: StillResponder,
    },
}

struct RetiredHeifTarget {
    target: EncoderInputTarget,
    proof: CompletedWork,
    _held_surface: Option<NativeSurface>,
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

    /// Ставит в асинхронную очередь GPU захват текущего живого видеокадра.
    pub(super) fn start_capture(
        &mut self,
        pipelines: &CameraPipelines,
        last_identity: Option<AwbFrameIdentity>,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        let VideoStillRequest { format, responder } = request;
        if self.active.is_some() {
            return reject_with(&responder, "предыдущее фото во время записи ещё выполняется");
        }
        let Some((source, window)) = pipelines.live_video_source() else {
            return reject_with(&responder, "живой видеокадр ISP ещё не готов");
        };
        let Some(identity) = last_identity else {
            return reject_with(&responder, "метаданные живого кадра видео-ISP ещё не поступили");
        };
        let extent = window.content();
        if let Err(reason) = self.ensure_target(extent) {
            return reject_with(&responder, &reason);
        }
        let Some(cached) = self.cached.as_mut() else {
            return reject_with(&responder, "внутренняя ошибка кэша цели видеофото");
        };
        if cached.compositor_slot_bound {
            return reject_with(&responder, "слот компоновщика видеофото ещё занят GPU");
        }

        match format {
            VideoStillFormat::Jpeg => {
                let byte_count = u64::from(extent.width) * u64::from(extent.height) * 4;
                let mut buffer = match HostReadbackBuffer::new(&self.context, byte_count) {
                    Ok(buf) => buf,
                    Err(error) => return reject_with(&responder, &format!("буфер readback видеофото: {error}")),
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
                            responder,
                        });
                        VideoProbeCommandOutcome::Applied
                    }
                    Err(error) => handle_submit_error(error, &responder),
                }
            }
            VideoStillFormat::Heif { surface } => {
                let image = match Rgba8StorageImage::new(&self.context, extent) {
                    Ok(img) => img,
                    Err(error) => return reject_with(&responder, &format!("RGBA8-картинка HEIF видеофото: {error}")),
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
                            responder,
                        });
                        VideoProbeCommandOutcome::Applied
                    }
                    Err(error) => handle_submit_error(error, &responder),
                }
            }
        }
    }

    /// Неблокирующий опрос текущего задания и отложенных swapchain HEIF.
    pub(super) fn poll(&mut self) {
        self.poll_retired();
        let Some(job) = self.active.take() else {
            return;
        };
        match job {
            ActiveJob::JpegReadback {
                work,
                buffer,
                extent,
                identity,
                responder,
            } => match self.submitter.poll(&work) {
                WorkStatus::Pending => {
                    self.active = Some(ActiveJob::JpegReadback {
                        work,
                        buffer,
                        extent,
                        identity,
                        responder,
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
                    let _ = responder.send(result);
                }
                WorkStatus::Failed(err) => {
                    self.release_compositor_slot();
                    let _ = responder.send(Err(format!("сбой GPU при чтении JPEG видеофото: {err:?}")));
                }
            },
            ActiveJob::HeifComposing {
                work,
                image,
                surface,
                extent,
                identity,
                responder,
            } => match self.submitter.poll(&work) {
                WorkStatus::Pending => {
                    self.active = Some(ActiveJob::HeifComposing {
                        work,
                        image,
                        surface,
                        extent,
                        identity,
                        responder,
                    });
                }
                WorkStatus::Completed(_) => {
                    self.release_compositor_slot();
                    let (presentation, held_surface) = presentation_for_encoder(surface);
                    let mut target = match EncoderInputTarget::attach(&self.context, presentation, extent) {
                        Ok(target) => target,
                        Err(EncoderAttachError { error, .. }) => {
                            drop(held_surface);
                            let _ = responder.send(Err(format!("attach поверхности HEIF видеофото: {error}")));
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
                                responder,
                            });
                        }
                        Err(PresentOnceError::NotSubmitted(error)) => {
                            let _ = target.try_detach_unpresented();
                            drop(held_surface);
                            let _ = responder.send(Err(format!("показ HEIF видеофото не начат: {error}")));
                        }
                        Err(PresentOnceError::SubmittedButNotPresented(sent)) => {
                            let _ = sent.work;
                            let _ = responder.send(Err(format!("показ HEIF видеофото сорвался: {}", sent.error)));
                        }
                    }
                }
                WorkStatus::Failed(err) => {
                    self.release_compositor_slot();
                    let _ = responder.send(Err(format!("сбой GPU при композиции HEIF видеофото: {err:?}")));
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
                responder,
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
                                responder,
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
                            let _ = responder.send(Err(format!("сбой копии HEIF видеофото: {err:?}")));
                            return;
                        }
                    },
                };
                match (*target).try_detach(&proof) {
                    Ok(DetachProgress::Detached(_surface)) => {
                        drop(held_surface);
                        let _ = responder.send(Ok(VideoStillCaptureResult {
                            kind: VideoStillKind::Heif,
                            width: extent.width,
                            height: extent.height,
                            rgba_bytes: Vec::new(),
                            sensor_timestamp_nanos: identity.sensor_timestamp_nanos,
                            sequence: identity.sequence,
                        }));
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
                            responder,
                        });
                    }
                    Ok(DetachProgress::DeviceWideWaitRequired(target)) => {
                        self.retire_heif_target(RetiredHeifTarget {
                            target: *target,
                            proof,
                            _held_surface: held_surface,
                        });
                        let _ = responder.send(Ok(VideoStillCaptureResult {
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
                        let _ = responder.send(Err(format!("разбор поверхности HEIF видеофото: {err}")));
                    }
                }
            }
        }
    }

    /// Освобождает незавершённую работу при остановке сессии показа.
    pub(super) fn shutdown(mut self, gpu_idle: bool) {
        let drained = self.submitter.drain(SHUTDOWN_DRAIN_TIMEOUT).is_ok();
        if let Some(job) = self.active.take() {
            let responder = match job {
                ActiveJob::JpegReadback { responder, .. } | ActiveJob::HeifComposing { responder, .. } => responder,
                ActiveJob::HeifPresenting { target, responder, .. } => {
                    if !gpu_idle || !drained {
                        std::mem::forget(target);
                    }
                    responder
                }
            };
            let _ = responder.send(Err("сессия камеры остановлена во время съёмки видеофото".to_owned()));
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

fn reject_with(responder: &StillResponder, reason: &str) -> VideoProbeCommandOutcome {
    let _ = responder.send(Err(reason.to_owned()));
    VideoProbeCommandOutcome::Rejected {
        reason: reason.to_owned(),
    }
}

fn handle_submit_error(
    error: SubmitError<gpu_vulkan::error::GpuError>,
    responder: &StillResponder,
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
