//! Настоящая GPU-часть снимка поверх `isp-vulkan::photo` и `gpu-vulkan` (`OneShotSubmitter`, `EncoderInputTarget`).
//!
//! # Что и в каком порядке происходит на GPU
//! ```text
//! capture_start:  импорт буфера камеры → acquire-fence в семафор → ОДИН короткий сабмит:
//!                 приём владения (FOREIGN → наша очередь) · копия полезной области в буфер снимка ·
//!                 возврат владения (наша очередь → FOREIGN)
//! capture_poll:   fence сабмита сигнален → запечатать буфер → кадр возвращается камере (кадр уже скопирован)
//! develop_*:      по полосе на сабмит (PhotoDeveloper), каждая полоса — свой fence, опрос без ожидания
//! present_*:      swapchain на поверхности кодера → копия картинки → present → неблокирующий разбор цели
//!                 (`present.rs`: опрос fence-ов показа на следующих кадрах, без ожидания)
//! ```
//! Приём и возврат владения — в ОДНОМ сабмите: кадр снимка не живёт в нашей очереди дольше копии, а fence копии
//! покрывает и возврат (соглашение «Лизинг и видоискатель» conventions).
//!
//! # Импорт и серии
//! У снимка СВОЙ импортёр (та же фабрика, что у показа) и свои номера серий: жизнь импорта по серии не
//! конфликтует с видоискателем, а чужой кэш снимок не засоряет.
//!
//! # Уничтожение
//! Ни одного бесконечного ожидания: остановка — `OneShotSubmitter::drain(teardown_timeout)`. Не успели — объекты
//! намеренно утекают (импортёр, лизинг, проявитель), см. [`StillGpu::abandon`].

use std::sync::Arc;
use std::time::Duration;

use camera_contract::frame_passport::StreamPassport;
use camera_contract::geometry::{PixelRect, PixelSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_readback::HostReadbackBuffer;
use gpu_vulkan::one_shot_queue::{DrainOutcome, OneShotSubmitter, SubmitError, WorkStatus};
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::sync::{GpuReleaseFence, import_wait_fence};
use isp_vulkan::photo::{
    CleanedPhotoMosaic, DevelopedPhoto, PendingRawCapture, PhotoConfig, PhotoDeveloper, PhotoError, RawCapture,
    RawCapturer, ThumbnailOutcome,
};
use raw_frame_stream::RawFrameLease;
use shell_contract::motion::MotionRing;
use shell_contract::surface::NativeSurface;
use still_contract::shot::{RawSamples16, Rgba8Image};

use super::gpu::{
    AbandonReport, CapturePoll, DenoiseStepInput, DenoiseStepPoll, DevelopCleanedStart, DevelopProgress, DevelopStart,
    PresentProgress, PresentRefusal, StillGpu,
};
use crate::config::StillDevelopConfig;
use crate::vulkan_backend::camera::denoise_runtime::ViewfinderDenoiseRuntime;
use crate::vulkan_backend::camera::{CameraFrameImporter, SharedImporterFactory, SubmissionSerial};
use denoise::{PollIo, StillDenoiseGpu, StillDenoiseIo};
use develop::{DevelopChannel, PendingDevelopSource};
use present::PresentChannel;
use workshop::{StillWorkshop, Ticket, collect_next_capture_buffer, request_next_capture_buffer};

mod denoise;
mod develop;
mod present;
mod workshop;

/// Слотов одноразовой очереди, зарезервированных вне проявления: копия RAW (1), шаг шумодава снимка (1) и показ в кодер (1).
const RESERVED_SUBMIT_SLOTS: usize = 3;

/// Настройки GPU снимков (из `StillDevelopConfig` и `VulkanBackendConfig`).
#[derive(Debug, Clone, Copy)]
pub struct VulkanStillSettings {
    pub photo: PhotoConfig,
    /// Сколько ждать GPU при остановке (`teardown_timeout` бэкенда).
    pub teardown_timeout: Duration,
    /// Сколько полос проявления может быть в полёте одновременно.
    pub max_slices_in_flight: usize,
    /// Сколько целей кодера, чей показ нельзя отследить, держать до остановки.
    pub retired_present_capacity: usize,
}

impl VulkanStillSettings {
    /// Настройки из секции `still` конфига рендера.
    pub fn from_config(config: &StillDevelopConfig, teardown_timeout: Duration) -> Self {
        Self {
            photo: config.photo,
            teardown_timeout,
            max_slices_in_flight: usize::try_from(config.max_slices_in_flight).unwrap_or(usize::MAX),
            retired_present_capacity: usize::try_from(config.retired_present_capacity).unwrap_or(usize::MAX),
        }
    }

    /// Ёмкость очереди одноразовой работы: полосы проявления в полёте + зарезервированные слоты копии и показа.
    pub fn submit_capacity(&self) -> usize {
        self.max_slices_in_flight.saturating_add(RESERVED_SUBMIT_SLOTS)
    }
}

/// Копия RAW в полёте.
struct CaptureJob {
    work: gpu_vulkan::one_shot_queue::SubmittedWork,
    pending: PendingRawCapture,
    lease: RawFrameLease,
    serial: SubmissionSerial,
}

/// GPU снимков под один поток кадров.
pub struct VulkanStillGpu {
    context: GpuContext,
    settings: VulkanStillSettings,
    submitter: OneShotSubmitter,
    capturer: RawCapturer,
    /// `Option`: при зависшем GPU импортёр намеренно утекает (`take` + `forget`).
    importer: Option<Box<dyn CameraFrameImporter>>,
    max_valid_width: u32,
    next_serial: u64,
    capture: Option<CaptureJob>,
    denoise: StillDenoiseGpu,
    develop: DevelopChannel,
    present: PresentChannel,
    /// Мастерская снимка (решение 144): подключение цели кодера и буфер следующей копии RAW — не на потоке
    /// рендера. `None` — поток не запустился: та же работа идёт на потоке рендера, как до 14c (медленнее, но верно).
    /// Общая на все GPU снимков одного движка (создаёт `maker`): GPU пересоздаётся при смене потока или потере,
    /// а мастерская живёт, пока жив движок. Поэтому её `Drop` (с ожиданием начатой работы) случается только при
    /// разборе движка, а не на потоке рендера посреди кадров или при отсоединении surface.
    workshop: Option<Arc<StillWorkshop>>,
    /// Буфер следующей копии RAW готовится в мастерской.
    next_capture_buffer: Option<Ticket<Result<HostReadbackBuffer, GpuError>>>,
    /// GPU объявлен потерянным ([`StillGpu::declare_lost`]): дальше им пользоваться нельзя.
    lost: bool,
}

impl VulkanStillGpu {
    /// Фабрика GPU снимков для движка: запускает мастерскую снимка ОДИН раз (решение 144) и отдаёт её каждому
    /// создаваемому GPU.
    #[allow(dead_code, reason = "тесты и простые сборочные стенды с runtime по умолчанию")]
    pub fn maker(
        context: &GpuContext,
        settings: VulkanStillSettings,
        importers: &SharedImporterFactory,
    ) -> super::engine::GpuMaker<Self> {
        let shared_runtime = Arc::new(std::sync::Mutex::new(ViewfinderDenoiseRuntime::default()));
        Self::maker_with_denoise(context, settings, importers, shared_runtime)
    }

    /// Фабрика GPU снимков с общим состоянием внешнего runtime шумодава (`preset`, `noise_table`, `motion_profile`).
    pub fn maker_with_denoise(
        context: &GpuContext,
        settings: VulkanStillSettings,
        importers: &SharedImporterFactory,
        denoise_runtime: Arc<std::sync::Mutex<ViewfinderDenoiseRuntime>>,
    ) -> super::engine::GpuMaker<Self> {
        let workshop = StillWorkshop::start()
            .inspect_err(|error| {
                tracing::warn!(target: super::LOG_TARGET, %error, "без мастерской: подготовка снимка — на потоке рендера");
            })
            .ok()
            .map(Arc::new);
        let (context, importers) = (context.clone(), importers.clone());
        Box::new(move |stream| {
            let runtime = denoise_runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            Self::new(&context, settings, &importers, stream, workshop.clone(), runtime)
        })
    }

    /// Создаёт GPU снимков под поток `stream`: очередь работ, захватчик, проявитель, импортёр. Выделяет буфер
    /// копии заранее (миллисекунды CPU), чтобы путь затвора его не выделял. `workshop` — мастерская движка
    /// (`None` — подготовка на потоке рендера).
    fn new(
        context: &GpuContext,
        settings: VulkanStillSettings,
        importers: &SharedImporterFactory,
        stream: &StreamPassport,
        workshop: Option<Arc<StillWorkshop>>,
        denoise_runtime: ViewfinderDenoiseRuntime,
    ) -> Result<Self, String> {
        let max_valid_width = stream.valid_area.size.width;
        let submitter =
            OneShotSubmitter::new(context, settings.submit_capacity()).map_err(|error| error.to_string())?;
        let mut capturer = RawCapturer::new(context, &settings.photo).map_err(|error| error.to_string())?;
        let developer =
            PhotoDeveloper::new(context, &settings.photo, max_valid_width).map_err(|error| error.to_string())?;
        let importer = importers.make(context).map_err(|error| error.to_string())?;
        capturer
            .prepare(stream.valid_area.size)
            .map_err(|error| error.to_string())?;
        let denoise = StillDenoiseGpu::new(context, settings.photo.lens_shading_map, denoise_runtime);
        Ok(Self {
            context: context.clone(),
            settings,
            submitter,
            capturer,
            importer: Some(importer),
            max_valid_width,
            next_serial: 1,
            capture: None,
            denoise,
            develop: DevelopChannel::new(developer),
            present: PresentChannel::new(settings.retired_present_capacity),
            workshop,
            next_capture_buffer: None,
            lost: false,
        })
    }

    fn valid_area(rect: PixelRect) -> ValidArea {
        ValidArea {
            left: rect.left,
            top: rect.top,
            width: rect.size.width,
            height: rect.size.height,
        }
    }

    /// Лизинг после неудавшегося запуска копии: GPU кадр не читал — возвращаем нетронутым.
    fn refuse_capture(&mut self, lease: RawFrameLease, serial: SubmissionSerial, error: String) -> Result<(), String> {
        lease.release_unused();
        if let Some(importer) = self.importer.as_mut() {
            importer.retire_completed(serial);
        }
        Err(error)
    }

    // ---- остановка ----

    /// Доводит до конца всё, что завершилось (после `drain`): копия возвращает кадр камере, проявление отменяется,
    /// показ разбирается. Вызывается, когда GPU подтверждённо простаивает.
    fn settle_after_idle(&mut self) {
        if let Some(job) = self.capture.take() {
            match self.submitter.poll(&job.work) {
                WorkStatus::Completed(proof) => {
                    let CaptureJob {
                        pending, lease, serial, ..
                    } = job;
                    // Результат копии не нужен (снимок брошен); подтверждение освобождает набор дескрипторов.
                    drop(self.capturer.complete_after_fence(pending, &proof));
                    lease.release_after_gpu_fence(GpuReleaseFence::already_signaled());
                    if let Some(importer) = self.importer.as_mut() {
                        importer.retire_completed(serial);
                    }
                }
                WorkStatus::Pending | WorkStatus::Failed(_) => {
                    // Исход неизвестен: лизинг не возвращаем (учтённая утечка), память копии остаётся (Drop).
                    let CaptureJob { pending, lease, .. } = job;
                    std::mem::forget(pending);
                    drop(lease);
                }
            }
        }
        self.develop.settle_after_idle(&mut self.submitter);
        self.denoise.settle_after_idle(PollIo {
            context: &self.context,
            submitter: &mut self.submitter,
            capturer: &mut self.capturer,
            importer: self.importer.as_deref_mut(),
            workshop: self.workshop.as_ref(),
            next_capture_buffer: &mut self.next_capture_buffer,
        });
        self.present.settle_after_idle(&mut self.submitter);
    }

    /// Буфер следующей копии RAW: в мастерской, если она есть, иначе здесь же (поток рендера, как до 14c).
    fn request_next_capture_buffer(&mut self, valid_size: PixelSize) {
        request_next_capture_buffer(
            &self.context,
            self.workshop.as_ref(),
            &mut self.capturer,
            &mut self.next_capture_buffer,
            valid_size,
        );
    }

    /// Забирает готовый буфер следующей копии из мастерской (без ожидания).
    fn collect_next_capture_buffer(&mut self) {
        collect_next_capture_buffer(&mut self.next_capture_buffer, &mut self.capturer);
    }
}

impl StillGpu for VulkanStillGpu {
    type Raw = RawCapture;
    type Denoised = Arc<CleanedPhotoMosaic>;
    type Image = DevelopedPhoto;

    fn serves(&self, stream: &StreamPassport) -> bool {
        stream.valid_area.size.width <= self.max_valid_width
    }

    fn capture_in_flight(&self) -> bool {
        self.capture.is_some()
    }

    fn denoise_in_flight(&self) -> bool {
        self.denoise.is_in_flight()
    }

    fn develop_in_flight(&self) -> bool {
        self.develop.in_flight()
    }

    fn present_in_flight(&self) -> bool {
        self.present.in_flight()
    }

    fn set_gyro_ring(&mut self, ring: Option<Arc<MotionRing>>) {
        self.denoise.set_gyro_ring(ring);
    }

    fn capture_start(&mut self, lease: RawFrameLease) -> Result<(), String> {
        let serial = SubmissionSerial(self.next_serial);
        self.next_serial += 1;
        if self.lost {
            return self.refuse_capture(lease, serial, "GPU снимков потерян".to_owned());
        }
        if self.capture.is_some() {
            return self.refuse_capture(lease, serial, "копия RAW уже идёт".to_owned());
        }
        let area = Self::valid_area(lease.passport().stream.valid_area);
        self.collect_next_capture_buffer();
        let Some(importer) = self.importer.as_mut() else {
            return self.refuse_capture(lease, serial, "импортёр снимков остановлен".to_owned());
        };
        let source = match importer.import_frame(&lease, serial) {
            Ok(source) => source,
            Err(error) => return self.refuse_capture(lease, serial, error.to_string()),
        };
        let wait = match lease
            .acquire_fence()
            .map_err(|error| format!("acquire-fence кадра: {error}"))
            .and_then(|fence| {
                import_wait_fence(&self.context, fence)
                    .map_err(|error| format!("импорт acquire-fence: {}", error.reason))
            }) {
            Ok(wait) => wait,
            Err(error) => return self.refuse_capture(lease, serial, error),
        };
        let context = self.context.clone();
        let mut recorded: Option<PendingRawCapture> = None;
        let submitted = self.submitter.submit(vec![wait], |command_buffer| {
            // Приём и возврат владения — в одном сабмите, копия между ними (см. модуль).
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            recorded = Some(self.capturer.record_capture(command_buffer, &source, area)?);
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok::<(), PhotoError>(())
        });
        match (submitted, recorded) {
            (Ok(work), Some(mut pending)) => {
                // Захват узнаёт записавшую работу: запечатать буфер можно только её доказательством.
                pending.note_submitted(&work);
                self.capture = Some(CaptureJob {
                    work,
                    pending,
                    lease,
                    serial,
                });
                Ok(())
            }
            (Ok(_), None) => {
                // Недостижимо (замыкание успешно только с записанной копией); GPU работу принял — кадр не возвращаем.
                drop(lease);
                Err("копия принята без записи: лизинг оставлен (учтённая утечка)".to_owned())
            }
            (Err(error), pending) => {
                // Работа GPU не принята: командный буфер выброшен, GPU кадр не читал.
                if let Some(pending) = pending
                    && let Err(discard) = self.capturer.discard_unsubmitted(pending)
                {
                    tracing::warn!(target: super::LOG_TARGET, error = %discard, "несостоявшаяся копия не сброшена");
                }
                let reason = match &error {
                    SubmitError::CapacityExhausted { capacity } => format!("очередь работ занята ({capacity} слотов)"),
                    SubmitError::Record(error) => format!("запись копии: {error}"),
                    SubmitError::Gpu(error) => format!("отправка копии: {error}"),
                };
                self.refuse_capture(lease, serial, reason)
            }
        }
    }

    fn capture_poll(&mut self) -> CapturePoll<RawCapture> {
        let Some(job) = self.capture.take() else {
            return CapturePoll::NothingInFlight;
        };
        match self.submitter.poll(&job.work) {
            WorkStatus::Pending => {
                self.capture = Some(job);
                CapturePoll::Pending
            }
            WorkStatus::Completed(proof) => {
                let CaptureJob {
                    pending, lease, serial, ..
                } = job;
                let completed = self.capturer.complete_after_fence(pending, &proof);
                // Копия на GPU закончена в любом случае (fence сигнален): кадр камере возвращаем.
                lease.release_after_gpu_fence(GpuReleaseFence::already_signaled());
                if let Some(importer) = self.importer.as_mut() {
                    importer.retire_completed(serial);
                }
                match completed {
                    Ok(raw) => {
                        // Буфер для следующей копии — заранее, вне пути затвора (и вне потока рендера).
                        self.request_next_capture_buffer(raw.size());
                        CapturePoll::Ready(raw)
                    }
                    Err(error) => CapturePoll::Failed(error.to_string()),
                }
            }
            WorkStatus::Failed(failure) => {
                // Исход неизвестен (потеря устройства): лизинг — учтённая утечка, память копии остаётся. GPU
                // снимков движок теперь считает потерянным (`Lost`): `capture_in_flight` не залипает в «занято».
                let CaptureJob { pending, lease, .. } = job;
                std::mem::forget(pending);
                drop(lease);
                CapturePoll::Lost(format!("опрос копии: {failure:?}"))
            }
        }
    }

    fn raw_samples(&self, raw: &RawCapture) -> Result<RawSamples16, String> {
        raw.samples().map_err(|error| error.to_string())
    }

    fn denoise_step_start(&mut self, input: DenoiseStepInput<'_>) -> Result<(), String> {
        let serial = SubmissionSerial(self.next_serial);
        self.next_serial += 1;
        if self.lost {
            input.lease.release_unused();
            if let Some(importer) = self.importer.as_mut() {
                importer.retire_completed(serial);
            }
            return Err("GPU снимков потерян".to_owned());
        }
        self.denoise.start_step(
            StillDenoiseIo {
                context: &self.context,
                submitter: &mut self.submitter,
                capturer: &mut self.capturer,
                importer: self.importer.as_deref_mut(),
                next_capture_buffer: &mut self.next_capture_buffer,
                serial,
            },
            input,
        )
    }

    fn denoise_step_poll(&mut self) -> DenoiseStepPoll<RawCapture, Arc<CleanedPhotoMosaic>> {
        self.denoise.poll_step(PollIo {
            context: &self.context,
            submitter: &mut self.submitter,
            capturer: &mut self.capturer,
            importer: self.importer.as_deref_mut(),
            workshop: self.workshop.as_ref(),
            next_capture_buffer: &mut self.next_capture_buffer,
        })
    }

    fn develop_start(&mut self, request: DevelopStart<'_, RawCapture>) -> Result<(), String> {
        self.develop.start(
            &self.context,
            self.settings,
            self.workshop.as_ref(),
            PendingDevelopSource::Raw {
                raw: request.raw.clone(),
                crop: request.crop,
            },
            request.params,
            request.crop.size,
            request.readback,
            request.rotation,
            request.flip,
        )
    }

    fn develop_start_cleaned(
        &mut self,
        request: DevelopCleanedStart<'_, Arc<CleanedPhotoMosaic>>,
    ) -> Result<(), String> {
        self.develop.start(
            &self.context,
            self.settings,
            self.workshop.as_ref(),
            PendingDevelopSource::Cleaned {
                cleaned: Arc::clone(request.cleaned),
                crop_in_valid: request.crop_in_valid,
            },
            request.params,
            request.crop_in_valid.size,
            request.readback,
            request.rotation,
            request.flip,
        )
    }

    fn develop_advance(&mut self, max_new_slices: u32) -> DevelopProgress<DevelopedPhoto> {
        self.develop.advance(&mut self.submitter, self.settings, max_new_slices)
    }

    fn take_readback(&self, image: &mut DevelopedPhoto) -> Option<Rgba8Image> {
        image.take_host_rgba8()
    }

    fn take_thumbnail(&self, image: &mut DevelopedPhoto) -> ThumbnailOutcome {
        image.take_thumbnail()
    }

    fn present_start(&mut self, image: &DevelopedPhoto, surface: NativeSurface) -> Result<(), PresentRefusal> {
        self.present.start(
            &self.context,
            &mut self.submitter,
            image.gpu_image(),
            surface,
            self.workshop.as_deref(),
        )
    }

    fn present_poll(&mut self) -> PresentProgress {
        self.present.poll(&mut self.submitter)
    }

    fn declare_lost(&mut self) {
        self.lost = true;
        // Лизинг кадра камеры НЕ возвращается: GPU мог ещё читать буфер (учтённая утечка лизинга, решение 43).
        if let Some(job) = self.capture.take() {
            std::mem::forget(job.pending);
            drop(job.lease);
        }
        self.denoise.abandon_leaking();
        self.develop.clear_leaking();
        self.present.declare_lost();
        if let Some(importer) = self.importer.take() {
            std::mem::forget(importer);
        }
    }

    fn abandon(&mut self) -> AbandonReport {
        let drained = matches!(
            self.submitter.drain(self.settings.teardown_timeout),
            Ok(DrainOutcome::Drained)
        );
        if drained {
            self.settle_after_idle();
        } else {
            // GPU не освободился: всё, что он может ещё читать или писать, остаётся в утечке.
            tracing::error!(target: super::LOG_TARGET, "GPU снимков не освободился за срок: объекты оставлены в утечку");
            if let Some(job) = self.capture.take() {
                std::mem::forget(job.pending);
                drop(job.lease);
            }
            self.denoise.abandon_leaking();
            self.present.abandon_leaking();
            self.develop.clear_leaking();
            if let Some(importer) = self.importer.take() {
                std::mem::forget(importer);
            }
        }
        AbandonReport { gpu_idle: drained }
    }
}
