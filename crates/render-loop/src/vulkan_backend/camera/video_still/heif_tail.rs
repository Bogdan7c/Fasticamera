//! Хвост HEIF-видеофото на рабочем потоке: подключение кодера фото, показ кадра в его поверхность, ожидание показа.
//!
//! # Зачем (сессия video 11a, пакет P4b)
//! Подключение поверхности аппаратного HEIF-кодера (`EncoderInputTarget::attach`: поверхность Vulkan, swapchain,
//! семафоры) и показ кадра в неё занимали поток рендера. Телефон 09.12: ролик с фото стоял ~0,66 с и был худшим по
//! частоте. Теперь поток рендера делает только неизбежное на GPU — компоновку полного кадра в собственную картинку
//! ([`gpu_vulkan::rgba8_image::Rgba8StorageImage`]) — и, увидев завершение, ОТДАЁТ картинку и поверхность хвосту.
//! Хвост выполняет остальное на отдельном потоке и отвечает приложению сам.
//!
//! # Границы
//! * хвост читает ТОЛЬКО собственную картинку, выход видеоцепочки ему не нужен: пока хвост работает, цепочку
//!   можно снимать (`VideoStillCapturer::reads_video_chain_output` его не учитывает);
//! * у хвоста своя очередь одноразовой работы ([`OneShotSubmitter`]): очередь устройства под замком контекста,
//!   поэтому сабмиты и показ с этого потока безопасны, а завершения потока рендера не пересекаются с хвостовыми;
//! * ничего не ждёт бесконечно: срок ответа — прежний ([`super::JOB_DEADLINE`], от создания запроса), общий предел
//!   жизни хвоста — [`TAIL_GIVE_UP`], остановка — флаг отмены ([`HeifTail::cancel_and_finish`]);
//! * ответ приложению уходит ровно один раз (билет [`JobTicket`]); при отмене хвост возвращает билет без ответа,
//!   и ответ с причиной даёт владелец захватчика;
//! * показ, который опросом не дождаться (`PresentsPending` после срока, `DeviceWideWaitRequired`), хвост отдаёт
//!   потоку рендера как [`RetiredHeifTarget`]: дальше цель опрашивается неблокирующе, как и раньше.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::encoder_input::{DetachProgress, EncoderAttachError, EncoderInputTarget, PresentOnceError};
use gpu_vulkan::one_shot_queue::{CompletedWork, OneShotSubmitter, SubmittedWork, WorkStatus};
use gpu_vulkan::rgba8_image::Rgba8StorageImage;
use gpu_vulkan::swapchain::PresentationSurface;
use shell_contract::surface::NativeSurface;
use shell_contract::time_source::{SharedTimeSource, TimeSource};
#[cfg(not(target_os = "android"))]
use shell_contract::turns;

use super::JOB_DEADLINE;
use super::ticket::JobTicket;
use crate::viewfinder::{AwbFrameIdentity, VideoStillCaptureResult, VideoStillKind, VideoStillPixels};

const LOG_TARGET: &str = "fasticamera::render::video_still";
/// Слотов очереди хвоста: показ один, достаточно одного.
const TAIL_SUBMITTER_CAPACITY: usize = 1;
/// Как часто хвост опрашивает GPU: хвост — отдельный поток, короткий сон не нагружает поток рендера.
const TAIL_POLL_PERIOD: Duration = Duration::from_millis(2);
/// Предел жизни хвоста от старта: дольше GPU/кодер ждать нельзя, объекты остаются в учтённой утечке.
const TAIL_GIVE_UP: Duration = Duration::from_secs(8);
/// Сколько хвост ждёт GPU при отмене, прежде чем оставить занятые объекты в утечке.
const CANCEL_DRAIN: Duration = Duration::from_millis(400);

const STAGE_COPY_TO_ENCODER: &str = "копия HEIF в поверхность кодера";
const STAGE_WAIT_PRESENT: &str = "ожидание показа HEIF кодером";

/// Цель HEIF-кодера, показ которой опросом сразу не завершить: поток рендера дорабатывает её неблокирующе.
pub(super) struct RetiredHeifTarget {
    pub(super) target: EncoderInputTarget,
    pub(super) proof: CompletedWork,
    pub(super) _held_surface: Option<NativeSurface>,
}

/// Всё, что нужно хвосту: собственная картинка кадра, поверхность кодера и билет ответа.
pub(super) struct HeifTailJob {
    pub(super) image: Rgba8StorageImage,
    pub(super) surface: NativeSurface,
    pub(super) extent: vk::Extent2D,
    pub(super) identity: AwbFrameIdentity,
    pub(super) ticket: JobTicket,
}

/// Подключение цели кодера. Шов нужен тестам: настоящий `attach` на стенде мгновенный, а на телефоне — именно он
/// занимал поток; тест подставляет подключение, которое ждёт ворот, и доказывает, что поток рендера не ждёт.
pub(super) trait EncoderAttacher: Send + 'static {
    fn attach(
        &self,
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
    ) -> Result<EncoderInputTarget, EncoderAttachError>;
}

/// Боевое подключение: `EncoderInputTarget::attach`.
pub(super) struct GpuEncoderAttacher;

impl EncoderAttacher for GpuEncoderAttacher {
    fn attach(
        &self,
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
    ) -> Result<EncoderInputTarget, EncoderAttachError> {
        EncoderInputTarget::attach(context, surface, extent)
    }
}

/// Чем закончился хвост (кроме ответа приложению, который он отправляет сам).
#[derive(Default)]
pub(super) struct TailReport {
    /// Цель, показ которой дорабатывает поток рендера (опросом).
    pub(super) retired: Option<RetiredHeifTarget>,
    /// Билет БЕЗ ответа: хвост остановлен отменой, ответ с причиной даёт владелец захватчика.
    pub(super) unanswered: Option<JobTicket>,
}

/// Хвост не запустился: поток не создан. Задание возвращено, чтобы владелец ответил приложению причиной.
pub(super) struct TailSpawnRefused {
    pub(super) reason: String,
    /// В коробке: задание крупное, а `Err` не должен раздувать `Result` (clippy `result_large_err`).
    pub(super) job: Option<Box<HeifTailJob>>,
}

/// Запущенный хвост (рабочий поток + флаг отмены).
pub(super) struct HeifTail {
    thread: JoinHandle<TailReport>,
    cancel: Arc<AtomicBool>,
}

impl HeifTail {
    /// Запускает хвост на отдельном потоке и сразу возвращается: поток рендера ничего не ждёт.
    pub(super) fn spawn(
        context: &GpuContext,
        job: HeifTailJob,
        attacher: impl EncoderAttacher,
        time: SharedTimeSource,
    ) -> Result<Self, TailSpawnRefused> {
        // Задание лежит в общей ячейке, пока поток его не заберёт: при отказе создания потока замыкание
        // уничтожается вместе с билетом, а ячейка позволяет вернуть задание и ответить приложению причиной.
        let shared_job = Arc::new(Mutex::new(Some(job)));
        let worker_job = Arc::clone(&shared_job);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_context = context.clone();
        let spawned = std::thread::Builder::new()
            .name("fasticamera-vidstill-heif-tail".to_owned())
            .spawn(move || {
                let job = worker_job.lock().unwrap_or_else(PoisonError::into_inner).take();
                match job {
                    Some(job) => run_tail(&worker_context, job, &worker_cancel, &attacher, time.as_ref()),
                    None => TailReport::default(),
                }
            });
        match spawned {
            Ok(thread) => {
                // Пошаговый режим: хвост доводится до конца, пока поток рендера держит ход, — момент его «готово» не
                // зависит от загрузки ПК. Итог забирает обычный опрос.
                #[cfg(not(target_os = "android"))]
                if turns::driven_by_steps() {
                    while !thread.is_finished() {
                        std::thread::sleep(TAIL_POLL_PERIOD);
                    }
                }
                Ok(Self { thread, cancel })
            }
            Err(error) => Err(TailSpawnRefused {
                reason: format!("поток хвоста HEIF видеофото не запущен: {error}"),
                job: shared_job
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                    .map(Box::new),
            }),
        }
    }

    /// Хвост закончил (опрос без ожидания).
    pub(super) fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Забирает итог закончившегося хвоста. Паника хвоста — в журнал: билет при раскрутке уничтожился, и `Drop`
    /// ответа уже отправил приложению отказ «запрос брошен без ответа», а GPU-объекты остались в утечке.
    pub(super) fn into_report(self) -> TailReport {
        match self.thread.join() {
            Ok(report) => report,
            Err(_panic) => {
                tracing::error!(target: LOG_TARGET, "хвост HEIF видеофото упал с паникой: ресурсы GPU в утечке");
                TailReport::default()
            }
        }
    }

    /// Останавливает хвост: ставит отмену и ждёт конца не дольше `wait`. Не успел (подключение кодера или драйвер
    /// не отпускают) — хвост возвращается как есть: владелец решает, бросить поток доживать (закрытие сессии) или
    /// дождаться позже (`into_report`).
    pub(super) fn cancel_and_finish(self, wait: Duration) -> Result<TailReport, Self> {
        self.cancel.store(true, Ordering::Release);
        let deadline = Instant::now() + wait;
        while !self.thread.is_finished() {
            if Instant::now() >= deadline {
                tracing::warn!(target: LOG_TARGET, "хвост HEIF видеофото не остановился в срок");
                return Err(self);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(self.into_report())
    }
}

/// Тело хвоста: подключить кодер, показать кадр, дождаться показа, ответить приложению.
fn run_tail(
    context: &GpuContext,
    job: HeifTailJob,
    cancel: &AtomicBool,
    attacher: &impl EncoderAttacher,
    time: &dyn TimeSource,
) -> TailReport {
    let started = Instant::now();
    let HeifTailJob {
        image,
        surface,
        extent,
        identity,
        mut ticket,
    } = job;
    let (presentation, held_surface) = presentation_for_encoder(surface);
    let mut target = match attacher.attach(context, presentation, extent) {
        Ok(target) => target,
        Err(EncoderAttachError { error, .. }) => {
            drop(held_surface);
            ticket.answer(Err(format!("attach поверхности HEIF видеофото: {error}")));
            return TailReport::default();
        }
    };
    let mut submitter = match OneShotSubmitter::new(context, TAIL_SUBMITTER_CAPACITY) {
        Ok(submitter) => submitter,
        Err(error) => {
            release_unpresented(target, held_surface);
            ticket.answer(Err(format!("очередь показа HEIF видеофото не создана: {error}")));
            return TailReport::default();
        }
    };
    let work = match target.present_once(&mut submitter, &image) {
        Ok(work) => work,
        Err(PresentOnceError::NotSubmitted(error)) => {
            release_unpresented(target, held_surface);
            ticket.answer(Err(format!("показ HEIF видеофото не начат: {error}")));
            return TailReport::default();
        }
        Err(PresentOnceError::SubmittedButNotPresented(sent)) => {
            let _ = sent.work;
            ticket.answer(Err(format!("показ HEIF видеофото сорвался: {}", sent.error)));
            return TailReport::default();
        }
    };
    let proof = match wait_for_copy(&mut submitter, &work, &mut ticket, cancel, started, time) {
        CopyWait::Completed(proof) => proof,
        CopyWait::Failed(reason) => {
            drop((image, target, held_surface));
            ticket.answer(Err(reason));
            return TailReport::default();
        }
        CopyWait::GaveUp => {
            // GPU так и не закончил копию: объекты, которые она читает/пишет, уничтожать нельзя.
            tracing::error!(target: LOG_TARGET, "копия HEIF видеофото не завершилась: объекты оставлены в утечке");
            ticket.answer(Err(format!("копия HEIF видеофото не завершилась за {TAIL_GIVE_UP:?}")));
            std::mem::forget((image, target, held_surface, submitter));
            return TailReport::default();
        }
        CopyWait::Cancelled => {
            tracing::warn!(target: LOG_TARGET, "хвост HEIF видеофото отменён до конца копии: объекты в утечке");
            std::mem::forget((image, target, held_surface, submitter));
            return TailReport {
                retired: None,
                unanswered: Some(ticket),
            };
        }
    };
    // Собственная картинка кадра больше не нужна: копия в поверхность кодера закончена.
    drop(image);
    finish_presentation(
        PresentedTarget {
            target,
            proof,
            held_surface,
        },
        &mut ticket,
        heif_result(extent, identity),
        cancel,
        time,
    )
}

/// Итог ожидания копии в поверхность кодера.
enum CopyWait {
    Completed(CompletedWork),
    /// GPU сообщил о сбое работы.
    Failed(String),
    /// Предел жизни хвоста вышел, копия не завершена.
    GaveUp,
    /// Остановка: копия не завершилась даже после короткого ожидания GPU.
    Cancelled,
}

/// Ждёт завершения копии (опрос с коротким сном на этом потоке). Срок ответа приложению истекает отказом с названием
/// этапа, но копию всё равно дожидаемся: цель кодера разобрать можно только после неё.
fn wait_for_copy(
    submitter: &mut OneShotSubmitter,
    work: &SubmittedWork,
    ticket: &mut JobTicket,
    cancel: &AtomicBool,
    started: Instant,
    time: &dyn TimeSource,
) -> CopyWait {
    let mut drained_on_cancel = false;
    loop {
        match submitter.poll(work) {
            WorkStatus::Completed(proof) => return CopyWait::Completed(proof),
            WorkStatus::Failed(error) => return CopyWait::Failed(format!("сбой копии HEIF видеофото: {error:?}")),
            WorkStatus::Pending => {}
        }
        if cancel.load(Ordering::Acquire) {
            if drained_on_cancel {
                return CopyWait::Cancelled;
            }
            // Отмена: GPU даём короткий шанс закончить, затем один последний опрос.
            drained_on_cancel = true;
            let _ = submitter.drain(CANCEL_DRAIN);
            continue;
        }
        // Предел зависания GPU — настоящее время; срок ответа приложению — часы порта.
        if started.elapsed() >= TAIL_GIVE_UP {
            return CopyWait::GaveUp;
        }
        ticket.expire_if_overdue(time.instant(), JOB_DEADLINE, STAGE_COPY_TO_ENCODER);
        std::thread::sleep(TAIL_POLL_PERIOD);
    }
}

/// Цель кодера после копии: доказательство завершения и держатель поверхности (на стенде).
struct PresentedTarget {
    target: EncoderInputTarget,
    proof: CompletedWork,
    held_surface: Option<NativeSurface>,
}

/// Ждёт окончания показа кадра кодером и отвечает приложению. Показ, который не дождаться в срок ответа или опросом,
/// отдаётся потоку рендера (`retired`), а не держит хвост.
fn finish_presentation(
    presented: PresentedTarget,
    ticket: &mut JobTicket,
    success: VideoStillCaptureResult,
    cancel: &AtomicBool,
    time: &dyn TimeSource,
) -> TailReport {
    let PresentedTarget {
        mut target,
        proof,
        held_surface,
    } = presented;
    loop {
        match target.try_detach(&proof) {
            Ok(DetachProgress::Detached(_surface)) => {
                drop(held_surface);
                ticket.answer(Ok(success));
                return TailReport::default();
            }
            Ok(DetachProgress::PresentsPending(pending)) => {
                target = *pending;
                ticket.expire_if_overdue(time.instant(), JOB_DEADLINE, STAGE_WAIT_PRESENT);
                let cancelled = cancel.load(Ordering::Acquire);
                if ticket.is_answered() || cancelled {
                    // Срок вышел (отказ уже ушёл) или остановка: показ не ждём на хвосте — цель доживает у потока
                    // рендера, где её опрашивают неблокирующе.
                    let retired = RetiredHeifTarget {
                        target,
                        proof,
                        _held_surface: held_surface,
                    };
                    return TailReport {
                        retired: Some(retired),
                        unanswered: None,
                    };
                }
                std::thread::sleep(TAIL_POLL_PERIOD);
            }
            Ok(DetachProgress::DeviceWideWaitRequired(pending)) => {
                // Показ опросом не узнать: кадр показан, фото готово; цель дорабатывает владелец (на простое).
                ticket.answer(Ok(success));
                let retired = RetiredHeifTarget {
                    target: *pending,
                    proof,
                    _held_surface: held_surface,
                };
                return TailReport {
                    retired: Some(retired),
                    unanswered: None,
                };
            }
            Err(error) => {
                drop(held_surface);
                ticket.answer(Err(format!("разбор поверхности HEIF видеофото: {error}")));
                return TailReport::default();
            }
        }
    }
}

/// Разбирает цель, в которую ничего не отправляли (или отправка сорвалась до GPU).
fn release_unpresented(target: EncoderInputTarget, held_surface: Option<NativeSurface>) {
    let _ = target.try_detach_unpresented();
    drop(held_surface);
}

/// Успешный итог HEIF-фото: пикселей на стороне хоста нет, кадр уже в поверхности кодера.
fn heif_result(extent: vk::Extent2D, identity: AwbFrameIdentity) -> VideoStillCaptureResult {
    VideoStillCaptureResult {
        kind: VideoStillKind::Heif,
        width: extent.width,
        height: extent.height,
        pixels: VideoStillPixels::InEncoderSurface,
        sensor_timestamp_nanos: identity.sensor_timestamp_nanos,
        sequence: identity.sequence,
    }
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
#[path = "heif_tail_tests.rs"]
mod tests;
