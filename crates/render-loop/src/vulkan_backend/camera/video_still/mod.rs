//! Неблокирующий захват кадра «фото во время записи видео» (`VD19` / A1) прямо из `VideoFastIsp`.
//!
//! # Архитектура
//! * При команде `VideoProbeCommand::CaptureVideoStill` не останавливает видеопоток, не переключает
//!   режим сенсора и не пропускает кадры кодера: берётся текущий живой выход [`VideoFastIsp`] (через
//!   `CameraPipelines::live_video_source`) в его `SampledRead(Fragment)` состоянии.
//! * `ImageCompositor` переносит содержимое `SampledImageView` в кэшированный [`ColorTarget`] формата
//!   `Rgba8Unorm` целевого видеоразрешения:
//!   - для `JPEG` результат асинхронно копируется в [`HostReadbackBuffer`] и после опроса fence
//!     запечатывается без блокировки потока рендера. Приложению уходит картинка над ТОЙ ЖЕ памятью (владение, а не
//!     копия байтов, `sealed_pixels`); сжатие и запись файла идут на рабочем потоке приложения;
//!   - для `HEIF` результат копируется GPU-в-GPU в [`Rgba8StorageImage`]; когда копия готова, картинка и поверхность
//!     кодера отдаются хвосту на рабочем потоке (`heif_tail`): подключение кодера, показ и ожидание показа идут
//!     там, а не на потоке рендера.
//! * Сабмиты захвата сигналят общий timeline-семафор ожидателя GPU ([`GpuDoneWake`]) так же, как шаги видео:
//!   завершение чтения будит поток рендера СОБЫТИЕМ, а не таймером.
//! * Опрос ([`VideoStillCapturer::poll`]) выполняется на каждом пробуждении потока рендера (шаги видео, тик показа,
//!   снятие взвода) без ожидания GPU и не зависит от прихода нового кадра камеры. У каждого запроса ровно один ответ:
//!   кадр либо типизированный отказ (в том числе по сроку `JOB_DEADLINE` с названием этапа).
//! * Обратное давление: пока задание не закончено (включая хвост HEIF), новое фото отклоняется явным отказом.

mod heif_tail;
mod sealed_pixels;
mod ticket;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::color_target::{
    ColorTarget, ColorTargetDesc, ColorTargetFormat, ColorTargetPreviousUse, ContentOnPrepare,
};
use gpu_vulkan::compositor::{BackgroundColor, CompositeRequest, ImageCompositor, LogicalRect};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::encoder_input::DetachProgress;
use gpu_vulkan::host_readback::HostReadbackBuffer;
use gpu_vulkan::one_shot_queue::{CompletedWork, OneShotSubmitter, SubmitError, SubmittedWork, WorkStatus};
use gpu_vulkan::rgba8_image::Rgba8StorageImage;
use gpu_vulkan::test_pattern::SurfaceTransform;
use shell_contract::surface::NativeSurface;
use shell_contract::time_source::SharedTimeSource;
use still_contract::shot::Rgba8Image;

use self::heif_tail::{GpuEncoderAttacher, HeifTail, HeifTailJob, RetiredHeifTarget, TailReport, TailSpawnRefused};
use self::sealed_pixels::SealedRgbaPixels;
use self::ticket::JobTicket;
use super::gpu_done_wake::GpuDoneWake;
use super::pipelines::CameraPipelines;
use super::pipelines::video_chain::pictures::FullPictureAge;
use crate::viewfinder::{
    AwbFrameIdentity, StillResponder, VIDEO_STILL_REPLY_DEADLINE, VideoProbeCommandOutcome, VideoStillCaptureResult,
    VideoStillFormat, VideoStillKind, VideoStillPixels, VideoStillRequest,
};

const LOG_TARGET: &str = "fasticamera::render::video_still";
const COMPOSITOR_SLOTS: usize = 1;
const SUBMITTER_CAPACITY: usize = 2;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
/// Сколько закрытие захватчика ждёт остановки хвоста HEIF (он сам ждёт GPU до `CANCEL_DRAIN`).
const TAIL_CANCEL_WAIT: Duration = Duration::from_millis(1_000);
const MAX_RETIRED_HEIF_TARGETS: usize = 4;
const JOB_DEADLINE: Duration = VIDEO_STILL_REPLY_DEADLINE;

struct CachedTarget {
    extent: vk::Extent2D,
    compositor: ImageCompositor,
    color_target: ColorTarget,
    /// `ImageCompositor` держит дескриптор слота 0 привязанным от сабмита до подтверждения fence.
    compositor_slot_bound: bool,
}

/// Задание в работе. Первые два варианта читают выход видеоцепочки на потоке рендера; хвост HEIF живёт на своём
/// потоке и читает только собственную картинку.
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
    /// Подключение кодера, показ и ожидание показа идут на рабочем потоке.
    HeifTail(HeifTail),
}

impl ActiveJob {
    /// Билет задания, пока оно на потоке рендера (у хвоста билет на его потоке).
    fn ticket_mut(&mut self) -> Option<&mut JobTicket> {
        match self {
            Self::JpegReadback { ticket, .. } | Self::HeifComposing { ticket, .. } => Some(ticket),
            Self::HeifTail(_) => None,
        }
    }

    /// На каком этапе стоит задание на потоке рендера (для отказа по сроку и диагностики): по нему сразу видно, что
    /// не двинулось. Срок хвоста HEIF отслеживает он сам.
    fn stage_label(&self) -> &'static str {
        match self {
            Self::JpegReadback { .. } => "чтение JPEG с GPU",
            Self::HeifComposing { .. } => "композиция HEIF на GPU",
            Self::HeifTail(_) => "хвост HEIF на рабочем потоке",
        }
    }

    /// Читает ли задание выход видеоцепочки (цепочку-источник нельзя уничтожать, пока да).
    fn reads_video_chain_output(&self) -> bool {
        match self {
            Self::JpegReadback { .. } | Self::HeifComposing { .. } => true,
            Self::HeifTail(_) => false,
        }
    }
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
    /// Часы порта: срок ответа приложению. Ожидания GPU и закрытие идут по настоящим.
    time: SharedTimeSource,
}

impl VideoStillCapturer {
    /// Создаёт очередь одноразовой работы для захвата фото из видеопотока.
    pub(super) fn new(context: &GpuContext, time: SharedTimeSource) -> Result<Self, String> {
        let submitter = OneShotSubmitter::new(context, SUBMITTER_CAPACITY)
            .map_err(|error| format!("не удалось создать очередь видеофото: {error}"))?;
        Ok(Self {
            context: context.clone(),
            submitter,
            cached: None,
            active: None,
            retired: Vec::new(),
            time,
        })
    }

    /// Читает ли задание в полёте выход видеоцепочки (его ещё опрашивать; цепочку-источник уничтожать нельзя).
    /// Хвост HEIF на рабочем потоке цепочку не читает и снятию не мешает.
    pub(super) fn reads_video_chain_output(&self) -> bool {
        self.active.as_ref().is_some_and(ActiveJob::reads_video_chain_output)
    }

    /// Ставит в асинхронную очередь GPU захват текущего живого видеокадра.
    ///
    /// Каждый исход — типизированный ответ в канал запроса: принятый запрос отвечает позже (из `poll` или с хвоста
    /// HEIF), отказ — здесь. `completion` — источник событий «GPU закончил»: сабмит захвата сигналит его так же, как
    /// шаги видео.
    pub(super) fn start_capture(
        &mut self,
        pipelines: &CameraPipelines,
        last_identity: Option<AwbFrameIdentity>,
        completion: &GpuDoneWake,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        let requested_at = request.requested_at();
        let VideoStillRequest { format, responder, .. } = request;
        // Хвост HEIF, уже ответивший приложению, не должен держать слот до следующего пробуждения: забираем его итог.
        self.reap_finished_tail();
        if let Some(reason) = queue_wait_refusal(requested_at, self.time.instant(), JOB_DEADLINE) {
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
        // Сигнал завершения: по нему поток-ожидатель разбудит поток рендера, когда GPU закончит чтение/копию.
        let signal = completion.next_signal();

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
                let submit = self.submitter.submit_signalling_timeline(
                    Vec::new(),
                    signal.map(|signal| signal.as_timeline_completion()),
                    |cb| {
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
                    },
                );
                match submit {
                    Ok(work) => {
                        if let Some(signal) = signal {
                            completion.note_submitted(signal);
                        }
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
                let submit = self.submitter.submit_signalling_timeline(
                    Vec::new(),
                    signal.map(|signal| signal.as_timeline_completion()),
                    |cb| {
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
                    },
                );
                match submit {
                    Ok(work) => {
                        if let Some(signal) = signal {
                            completion.note_submitted(signal);
                        }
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

    /// Неблокирующий опрос текущего задания и отложенных целей HEIF. Зовётся на КАЖДОМ пробуждении потока
    /// рендера (шаги видео и тик показа), а не только когда освободился слот кольца: иначе задание, которому не
    /// пришёл ни один новый кадр, никто бы не двигал и приложение ждало бы до таймаута.
    pub(super) fn poll(&mut self) {
        self.poll_retired();
        let Some(mut job) = self.active.take() else {
            return;
        };
        let stage = job.stage_label();
        if let Some(ticket) = job.ticket_mut() {
            ticket.expire_if_overdue(self.time.instant(), JOB_DEADLINE, stage);
        }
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
                    ticket.answer(jpeg_result(buffer, &proof, extent, identity));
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
                    if ticket.is_answered() {
                        // Срок вышел и отказ уже отправлен: кодер приложением брошен, показывать в него нечего.
                        drop((image, surface));
                        return;
                    }
                    self.hand_over_to_heif_tail(HeifTailJob {
                        image,
                        surface,
                        extent,
                        identity,
                        ticket,
                    });
                }
                WorkStatus::Failed(err) => {
                    self.release_compositor_slot();
                    ticket.answer(Err(format!("сбой GPU при композиции HEIF видеофото: {err:?}")));
                }
            },
            ActiveJob::HeifTail(tail) => {
                // Хвост ещё работает на своём потоке: поток рендера его не ждёт; закончил — забираем итог.
                self.active = Some(ActiveJob::HeifTail(tail));
                self.reap_finished_tail();
            }
        }
    }

    /// Отдаёт готовую композицию хвосту на рабочем потоке: подключение кодера, показ и ожидание показа — не на потоке
    /// рендера. Не запустившийся поток — отказ с причиной (ответ приложению), а не молчание.
    fn hand_over_to_heif_tail(&mut self, job: HeifTailJob) {
        match HeifTail::spawn(&self.context, job, GpuEncoderAttacher, Arc::clone(&self.time)) {
            Ok(tail) => self.active = Some(ActiveJob::HeifTail(tail)),
            Err(TailSpawnRefused { reason, job }) => {
                tracing::error!(target: LOG_TARGET, %reason, "хвост HEIF видеофото не запущен");
                if let Some(mut job) = job {
                    job.ticket.answer(Err(reason));
                }
            }
        }
    }

    /// Если хвост HEIF закончил, забирает его итог и освобождает слот задания (без ожидания).
    fn reap_finished_tail(&mut self) {
        if matches!(&self.active, Some(ActiveJob::HeifTail(tail)) if tail.is_finished())
            && let Some(ActiveJob::HeifTail(tail)) = self.active.take()
        {
            self.collect_tail_report(tail.into_report());
        }
    }

    /// Принимает итог закончившегося хвоста: цель с неоконченным показом переходит к опросу потока рендера.
    fn collect_tail_report(&mut self, report: TailReport) {
        let TailReport { retired, unanswered } = report;
        if let Some(retired) = retired {
            self.retire_heif_target(retired);
        }
        if let Some(mut ticket) = unanswered {
            // Хвост остановлен не нашей отменой (она забирает итог сама): ответ всё равно должен уйти.
            ticket.answer(Err("хвост HEIF видеофото остановлен до ответа".to_owned()));
        }
    }

    /// Освобождает незавершённую работу при закрытии захватчика (снятие видеопути или остановка сессии): задание в
    /// полёте получает типизированный отказ `cause`. `gpu_idle` — GPU закончил все сабмиты, иначе объекты GPU
    /// намеренно оставляются в учтённой утечке.
    pub(super) fn shutdown(mut self, gpu_idle: bool, cause: StillAbortCause) {
        let drained = self.submitter.drain(SHUTDOWN_DRAIN_TIMEOUT).is_ok();
        match self.active.take() {
            Some(ActiveJob::HeifTail(tail)) => {
                // Хвост останавливается отменой; неотвеченный билет получает причину закрытия, недоработанный показ
                // уходит к отложенным целям (ниже они разбираются или остаются в утечке по `gpu_idle`).
                match tail.cancel_and_finish(TAIL_CANCEL_WAIT) {
                    Ok(TailReport { retired, unanswered }) => {
                        if let Some(mut ticket) = unanswered {
                            ticket.answer(Err(cause.reason().to_owned()));
                        }
                        if let Some(retired) = retired {
                            self.retired.push(retired);
                        }
                    }
                    // Хвост не остановился в срок: поток доживает сам (билет у него, он ответит или его `Drop`
                    // ответит отказом «брошен»), его GPU-объекты остаются у него.
                    Err(still_running) => drop(still_running),
                }
            }
            Some(mut job) => {
                if let Some(ticket) = job.ticket_mut() {
                    ticket.answer(Err(cause.reason().to_owned()));
                }
            }
            None => {}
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

/// Запечатывает буфер чтения и отдаёт приложению картинку над ТОЙ ЖЕ памятью: байты не копируются (раньше
/// `to_vec()` копировал ~33 МБ кадра 4K на потоке рендера).
fn jpeg_result(
    buffer: HostReadbackBuffer,
    proof: &CompletedWork,
    extent: vk::Extent2D,
    identity: AwbFrameIdentity,
) -> Result<VideoStillCaptureResult, String> {
    let sealed = buffer
        .seal(proof)
        .map_err(|err| format!("не удалось запечатать буфер JPEG видеофото: {:?}", err.reason))?;
    let size = PixelSize {
        width: extent.width,
        height: extent.height,
    };
    let image = Rgba8Image::new(size, Arc::new(SealedRgbaPixels(sealed)))
        .map_err(|error| format!("буфер JPEG видеофото не совпал с размером кадра: {error}"))?;
    Ok(VideoStillCaptureResult {
        kind: VideoStillKind::Jpeg,
        width: extent.width,
        height: extent.height,
        pixels: VideoStillPixels::Rgba8(image),
        sensor_timestamp_nanos: identity.sensor_timestamp_nanos,
        sequence: identity.sequence,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Рендер ждёт меньше приложения: иначе приложение скажет «таймаут» раньше, чем рендер назовёт этап.
    #[test]
    fn the_render_deadline_is_shorter_than_the_apps_five_second_wait() {
        assert!(JOB_DEADLINE < Duration::from_secs(5));
    }
}
