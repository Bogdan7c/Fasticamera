//! Регистратор постоянного измерителя видеопути на стороне бэкенда (кадр экрана, шаг видео, кодер, GPU).
//!
//! # Владение и потоки
//! Один регистратор на бэкенд (`Arc`), его клоны держат владельцы состояния на потоке рендера: бэкенд (окно замера,
//! снимок), сессия показа (кадр экрана), сессия камеры (шаги), кодер, таймер GPU. Запись — методы-намерения ниже
//! (`record_*`, `note_*`): каждая — несколько `Relaxed`-атомиков, без выделений памяти и блокировок. Единственный
//! `Mutex` (факты поверхности кодера) пишется раз при подключении кодера и читается при опросе диагностики — не на
//! пути кадра.
//!
//! # Окно замера
//! [`PathTimingRecorder::start_window`] сбрасывает все гистограммы и счётчики. Накопительные счётчики потерь видеопробы
//! (`VideoProbeSinkDiagnostics`) живут в другом месте и окном не затрагиваются.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::EncoderAttachTiming;
use super::histogram::{CountDistribution, DurationHistogram};
use super::route::{EncoderRouteCounters, StepRoute, ThroughChainReason};
use super::status::{
    AppliedPreviewScale, BackendPathTiming, DisplayFrameCpuTiming, DisplayFrameGpuTiming, EncoderSurfaceFacts,
    EncoderTiming, GpuWakeMode, VideoPathDistributions, VideoPathSwitchesStatus, VideoStepCpuTiming,
    VideoStepGpuTiming,
};

/// Стадия CPU кадра экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayFrameStage {
    SlotFenceWait,
    AcquireImage,
    LatchWait,
    UiPlan,
    Record,
    Submit,
    QueuePresent,
    /// От сабмита кадра экрана до отдачи его показа (отложенный показ: ждал готовности GPU и пробуждения потока).
    SubmitToPresent,
    FrameTotal,
}

/// Стадия GPU кадра экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayGpuStage {
    FrameTotal,
    Compose,
    Ui,
}

/// Исход попытки взять картинку кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderAcquireOutcome {
    /// Картинка получена.
    ImageTaken,
    /// Свободной картинки нет (`Busy`).
    NoFreeImage,
}

/// GPU-времена одного шага видео, собранные после его fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepGpuSample {
    pub denoise_align: Duration,
    pub isp_warp: Duration,
    /// `None` — копия в кодер в этом шаге не записывалась (не попадает в сводку компоновки).
    pub encoder_compose: Option<Duration>,
    pub step_total: Duration,
}

#[derive(Debug, Default)]
struct DisplayFrameCells {
    frames_started: AtomicU64,
    frames_display_suppressed: AtomicU64,
    ticks_skipped_screen_busy: AtomicU64,
    ticks_skipped_previous_present_pending: AtomicU64,
    slot_fence_wait: DurationHistogram,
    acquire_image: DurationHistogram,
    latch_wait: DurationHistogram,
    ui_plan: DurationHistogram,
    record: DurationHistogram,
    submit: DurationHistogram,
    queue_present: DurationHistogram,
    submit_to_present: DurationHistogram,
    frame_total: DurationHistogram,
    gpu_frame_total: DurationHistogram,
    gpu_compose: DurationHistogram,
    gpu_ui: DurationHistogram,
}

#[derive(Debug, Default)]
struct VideoStepCells {
    step: DurationHistogram,
    steps_submitted: AtomicU64,
    queue_overflow_frames: AtomicU64,
    steps_per_wake_thread_loop: CountDistribution<5>,
    queued_frames_at_wake: CountDistribution<4>,
    frame_wait_at_step_start: DurationHistogram,
    gpu_denoise_align: DurationHistogram,
    gpu_isp_warp: DurationHistogram,
    gpu_encoder_compose: DurationHistogram,
    gpu_step_total: DurationHistogram,
}

#[derive(Debug, Default)]
struct EncoderCells {
    acquire_taken: DurationHistogram,
    acquire_no_free_image: DurationHistogram,
    queue_present: DurationHistogram,
    poll_still: DurationHistogram,
    arrival_to_submit: DurationHistogram,
    arrival_to_present: DurationHistogram,
}

/// Счётчики маршрутов шагов (атомики: запись на пути кадра без блокировок).
#[derive(Debug, Default)]
struct RouteCells {
    direct: AtomicU64,
    through_chain: [AtomicU64; ThroughChainReason::COUNT],
}

/// Регистратор измерителя (см. описание модуля).
#[derive(Debug)]
pub struct PathTimingRecorder {
    display: DisplayFrameCells,
    steps: VideoStepCells,
    encoder: EncoderCells,
    /// Факты поверхности кодера: пишутся раз при подключении, живут до следующего подключения (не сбрасываются
    /// окном: это свойство устройства, а не замер).
    surface_facts: Mutex<Option<EncoderSurfaceFacts>>,
    /// Замер последнего подключения кодера: пишется раз на запись, окном не сбрасывается (иначе замер, снятый до
    /// начала окна, пропал бы к опросу).
    attach_timing: Mutex<Option<EncoderAttachTiming>>,
    /// Маршруты кадра файла принятых сабмитов за окно (прямые шаги и шаги через картинку цепочки по причинам).
    routes: RouteCells,
    /// Размер превью, выбранный при взводе (0 — не выбран, 1 — полное, 2 — половинное); не сбрасывается окном.
    applied_preview: std::sync::atomic::AtomicU8,
    /// Чем поток узнаёт о завершении GPU (`GpuWakeMode` числом); не сбрасывается окном.
    gpu_wake: std::sync::atomic::AtomicU8,
    /// Применённые значения переключателей A/B (из конфига, неизменны).
    switches: VideoPathSwitchesStatus,
}

impl Default for PathTimingRecorder {
    fn default() -> Self {
        Self::new(VideoPathSwitchesStatus::default())
    }
}

impl PathTimingRecorder {
    /// Пустой регистратор; `switches` — что бэкенд реально применил (отдаётся в статусе как есть).
    pub fn new(switches: VideoPathSwitchesStatus) -> Self {
        Self {
            display: DisplayFrameCells::default(),
            steps: VideoStepCells::default(),
            encoder: EncoderCells::default(),
            surface_facts: Mutex::new(None),
            attach_timing: Mutex::new(None),
            routes: RouteCells::default(),
            applied_preview: std::sync::atomic::AtomicU8::new(0),
            gpu_wake: std::sync::atomic::AtomicU8::new(0),
            switches,
        }
    }

    // ---- кадр экрана ----

    /// Тик дошёл до кадра экрана.
    pub fn note_display_frame_started(&self) {
        self.display.frames_started.fetch_add(1, Ordering::Relaxed);
    }

    /// Тик пропущен подавлением `ScreenPresentation`.
    pub fn note_display_frame_suppressed(&self) {
        self.display.frames_display_suppressed.fetch_add(1, Ordering::Relaxed);
    }

    /// Тик пропущен: экран не успел освободиться за короткий бюджет ожидания взведённого видеопути.
    pub fn note_display_tick_skipped_screen_busy(&self) {
        self.display.ticks_skipped_screen_busy.fetch_add(1, Ordering::Relaxed);
    }

    /// Тик пропущен: предыдущий кадр экрана сабмичен, но его показ ещё ждёт готовности GPU (отложенный показ), новый
    /// кадр начинать нельзя.
    pub fn note_display_tick_skipped_previous_present_pending(&self) {
        self.display
            .ticks_skipped_previous_present_pending
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Длительность стадии CPU кадра экрана.
    pub fn record_display_stage(&self, stage: DisplayFrameStage, duration: Duration) {
        let cells = &self.display;
        let histogram = match stage {
            DisplayFrameStage::SlotFenceWait => &cells.slot_fence_wait,
            DisplayFrameStage::AcquireImage => &cells.acquire_image,
            DisplayFrameStage::LatchWait => &cells.latch_wait,
            DisplayFrameStage::UiPlan => &cells.ui_plan,
            DisplayFrameStage::Record => &cells.record,
            DisplayFrameStage::Submit => &cells.submit,
            DisplayFrameStage::QueuePresent => &cells.queue_present,
            DisplayFrameStage::SubmitToPresent => &cells.submit_to_present,
            DisplayFrameStage::FrameTotal => &cells.frame_total,
        };
        histogram.record(duration);
    }

    /// Записывает время стадии кадра экрана от `started` до «сейчас» и возвращает «сейчас» (начало следующей стадии).
    pub fn record_display_stage_since(&self, stage: DisplayFrameStage, started: Instant) -> Instant {
        let now = Instant::now();
        self.record_display_stage(stage, now.saturating_duration_since(started));
        now
    }

    /// Длительность стадии GPU кадра экрана.
    pub fn record_display_gpu(&self, stage: DisplayGpuStage, duration: Duration) {
        let cells = &self.display;
        let histogram = match stage {
            DisplayGpuStage::FrameTotal => &cells.gpu_frame_total,
            DisplayGpuStage::Compose => &cells.gpu_compose,
            DisplayGpuStage::Ui => &cells.gpu_ui,
        };
        histogram.record(duration);
    }

    // ---- шаги видео ----

    /// Длительность одного шага на CPU.
    pub fn record_step_cpu(&self, duration: Duration) {
        self.steps.step.record(duration);
    }

    /// Сколько кадров лежало в очереди на старте шага: возраст кадра, чей шаг начался.
    pub fn record_frame_wait_at_step_start(&self, wait: Duration) {
        self.steps.frame_wait_at_step_start.record(wait);
    }

    /// Итог пробуждения шагов: глубина очереди на входе и число принятых шагов.
    pub fn note_video_wake(&self, queued_frames_at_entry: usize, steps_submitted: usize) {
        self.steps.queued_frames_at_wake.record(queued_frames_at_entry);
        self.steps.steps_per_wake_thread_loop.record(steps_submitted);
        self.steps
            .steps_submitted
            .fetch_add(steps_submitted as u64, Ordering::Relaxed);
    }

    /// Кадры, вытесненные переполнением очереди видоискателя.
    pub fn note_queue_overflow_frames(&self, frames: u64) {
        if frames > 0 {
            self.steps.queue_overflow_frames.fetch_add(frames, Ordering::Relaxed);
        }
    }

    /// GPU-времена собранного шага.
    pub fn record_step_gpu(&self, sample: StepGpuSample) {
        let cells = &self.steps;
        cells.gpu_denoise_align.record(sample.denoise_align);
        cells.gpu_isp_warp.record(sample.isp_warp);
        if let Some(compose) = sample.encoder_compose {
            cells.gpu_encoder_compose.record(compose);
        }
        cells.gpu_step_total.record(sample.step_total);
    }

    // ---- кодер ----

    /// Одна попытка взять картинку кодера: исход и длительность.
    pub fn record_encoder_acquire(&self, outcome: EncoderAcquireOutcome, duration: Duration) {
        match outcome {
            EncoderAcquireOutcome::ImageTaken => self.encoder.acquire_taken.record(duration),
            EncoderAcquireOutcome::NoFreeImage => self.encoder.acquire_no_free_image.record(duration),
        }
    }

    /// `vkQueuePresentKHR` кодера.
    pub fn record_encoder_queue_present(&self, duration: Duration) {
        self.encoder.queue_present.record(duration);
    }

    /// Продвижение видеофото на пробуждении.
    pub fn record_poll_still(&self, duration: Duration) {
        self.encoder.poll_still.record(duration);
    }

    /// От прихода кадра до принятого сабмита шага с его картинкой для кодера.
    pub fn record_arrival_to_encoder_submit(&self, duration: Duration) {
        self.encoder.arrival_to_submit.record(duration);
    }

    /// От прихода кадра до `vkQueuePresentKHR` его картинки кодеру.
    pub fn record_arrival_to_encoder_present(&self, duration: Duration) {
        self.encoder.arrival_to_present.record(duration);
    }

    /// Запоминает факты поверхности кодера (раз при подключении).
    pub fn set_encoder_surface_facts(&self, facts: EncoderSurfaceFacts) {
        *self.surface_facts.lock().unwrap_or_else(PoisonError::into_inner) = Some(facts);
    }

    /// Запоминает замер подключения кодера (раз на запись). Номер подключения ставит регистратор: прошлый + 1.
    pub fn record_encoder_attach(&self, mut timing: EncoderAttachTiming) {
        let mut slot = self.attach_timing.lock().unwrap_or_else(PoisonError::into_inner);
        timing.attach_number = slot.map_or(0, |previous| previous.attach_number) + 1;
        *slot = Some(timing);
    }

    /// Шаг принят в очередь GPU: считаем его маршрут (прямая запись или причина прежнего пути).
    pub fn note_encoder_route(&self, route: StepRoute) {
        match route {
            StepRoute::Direct => {
                self.routes.direct.fetch_add(1, Ordering::Relaxed);
            }
            StepRoute::ThroughChainImage(reason) => {
                self.routes.through_chain[reason.index()].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Видеоцепочка выбрала размер превью прямых шагов при взводе (`NotChosen` — цепочка снята).
    pub fn note_applied_preview(&self, scale: AppliedPreviewScale) {
        let code = match scale {
            AppliedPreviewScale::NotChosen => 0,
            AppliedPreviewScale::Full => 1,
            AppliedPreviewScale::Half => 2,
        };
        self.applied_preview.store(code, Ordering::Relaxed);
    }

    /// Бэкенд сообщает, чем поток узнаёт о завершении работы GPU (при создании сессии камеры и при отказе ожидателя).
    pub fn note_gpu_wake_mode(&self, mode: GpuWakeMode) {
        let code = match mode {
            GpuWakeMode::NotAttached => 0,
            GpuWakeMode::Event => 1,
            GpuWakeMode::PollingWaiterNotStarted => 2,
            GpuWakeMode::PollingWaiterStopped => 3,
        };
        self.gpu_wake.store(code, Ordering::Relaxed);
    }

    // ---- окно и снимок ----

    /// Начало нового окна: все гистограммы и счётчики обнуляются. Факты поверхности кодера остаются.
    pub fn start_window(&self) {
        let display = &self.display;
        display.frames_started.store(0, Ordering::Relaxed);
        display.frames_display_suppressed.store(0, Ordering::Relaxed);
        display.ticks_skipped_screen_busy.store(0, Ordering::Relaxed);
        display
            .ticks_skipped_previous_present_pending
            .store(0, Ordering::Relaxed);
        for histogram in [
            &display.slot_fence_wait,
            &display.acquire_image,
            &display.latch_wait,
            &display.ui_plan,
            &display.record,
            &display.submit,
            &display.queue_present,
            &display.submit_to_present,
            &display.frame_total,
            &display.gpu_frame_total,
            &display.gpu_compose,
            &display.gpu_ui,
        ] {
            histogram.clear();
        }
        let steps = &self.steps;
        steps.steps_submitted.store(0, Ordering::Relaxed);
        steps.queue_overflow_frames.store(0, Ordering::Relaxed);
        steps.steps_per_wake_thread_loop.clear();
        steps.queued_frames_at_wake.clear();
        for histogram in [
            &steps.step,
            &steps.frame_wait_at_step_start,
            &steps.gpu_denoise_align,
            &steps.gpu_isp_warp,
            &steps.gpu_encoder_compose,
            &steps.gpu_step_total,
        ] {
            histogram.clear();
        }
        self.routes.direct.store(0, Ordering::Relaxed);
        for counter in &self.routes.through_chain {
            counter.store(0, Ordering::Relaxed);
        }
        let encoder = &self.encoder;
        for histogram in [
            &encoder.acquire_taken,
            &encoder.acquire_no_free_image,
            &encoder.queue_present,
            &encoder.poll_still,
            &encoder.arrival_to_submit,
            &encoder.arrival_to_present,
        ] {
            histogram.clear();
        }
    }

    /// Сводка за окно (сканирует корзины: звать на опросе диагностики, а не на каждом кадре).
    pub fn snapshot(&self) -> BackendPathTiming {
        let display = &self.display;
        let steps = &self.steps;
        let encoder = &self.encoder;
        BackendPathTiming {
            display_frame_cpu: DisplayFrameCpuTiming {
                frames_started: display.frames_started.load(Ordering::Relaxed),
                frames_display_suppressed: display.frames_display_suppressed.load(Ordering::Relaxed),
                ticks_skipped_screen_busy: display.ticks_skipped_screen_busy.load(Ordering::Relaxed),
                ticks_skipped_previous_present_pending: display
                    .ticks_skipped_previous_present_pending
                    .load(Ordering::Relaxed),
                slot_fence_wait: display.slot_fence_wait.summary(),
                acquire_image: display.acquire_image.summary(),
                latch_wait: display.latch_wait.summary(),
                ui_plan: display.ui_plan.summary(),
                record: display.record.summary(),
                submit: display.submit.summary(),
                queue_present: display.queue_present.summary(),
                submit_to_present: display.submit_to_present.summary(),
                frame_total: display.frame_total.summary(),
            },
            video_step_cpu: VideoStepCpuTiming {
                step: steps.step.summary(),
                steps_submitted: steps.steps_submitted.load(Ordering::Relaxed),
                queue_overflow_frames: steps.queue_overflow_frames.load(Ordering::Relaxed),
            },
            encoder: EncoderTiming {
                acquire_taken: encoder.acquire_taken.summary(),
                acquire_no_free_image: encoder.acquire_no_free_image.summary(),
                queue_present: encoder.queue_present.summary(),
                poll_still: encoder.poll_still.summary(),
                arrival_to_submit: encoder.arrival_to_submit.summary(),
                arrival_to_present: encoder.arrival_to_present.summary(),
                surface: *self.surface_facts.lock().unwrap_or_else(PoisonError::into_inner),
                attach: *self.attach_timing.lock().unwrap_or_else(PoisonError::into_inner),
            },
            video_step_gpu: VideoStepGpuTiming {
                denoise_align: steps.gpu_denoise_align.summary(),
                isp_warp: steps.gpu_isp_warp.summary(),
                encoder_compose: steps.gpu_encoder_compose.summary(),
                step_total: steps.gpu_step_total.summary(),
            },
            display_frame_gpu: DisplayFrameGpuTiming {
                frame_total: display.gpu_frame_total.summary(),
                compose: display.gpu_compose.summary(),
                ui: display.gpu_ui.summary(),
            },
            distributions: VideoPathDistributions {
                steps_per_wake_thread_loop: steps.steps_per_wake_thread_loop.snapshot(),
                queued_frames_at_wake: steps.queued_frames_at_wake.snapshot(),
                frame_wait_at_step_start: steps.frame_wait_at_step_start.summary(),
            },
            encoder_routes: EncoderRouteCounters {
                direct: self.routes.direct.load(Ordering::Relaxed),
                through_chain: std::array::from_fn(|index| self.routes.through_chain[index].load(Ordering::Relaxed)),
            },
            applied_preview: match self.applied_preview.load(Ordering::Relaxed) {
                1 => AppliedPreviewScale::Full,
                2 => AppliedPreviewScale::Half,
                _ => AppliedPreviewScale::NotChosen,
            },
            gpu_wake: match self.gpu_wake.load(Ordering::Relaxed) {
                1 => GpuWakeMode::Event,
                2 => GpuWakeMode::PollingWaiterNotStarted,
                3 => GpuWakeMode::PollingWaiterStopped,
                _ => GpuWakeMode::NotAttached,
            },
            switches: self.switches,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn a_fresh_recorder_reports_an_all_zero_snapshot() {
        let snapshot = PathTimingRecorder::default().snapshot();
        assert_eq!(snapshot, BackendPathTiming::default());
    }

    #[test]
    fn each_stage_lands_in_its_own_summary_with_its_own_value() {
        let recorder = PathTimingRecorder::default();
        recorder.record_display_stage(DisplayFrameStage::SlotFenceWait, ms(7));
        recorder.record_display_stage(DisplayFrameStage::AcquireImage, ms(2));
        recorder.record_encoder_acquire(EncoderAcquireOutcome::ImageTaken, ms(1));
        recorder.record_encoder_acquire(EncoderAcquireOutcome::NoFreeImage, ms(3));
        recorder.record_encoder_acquire(EncoderAcquireOutcome::NoFreeImage, ms(4));
        recorder.record_step_cpu(ms(5));
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.display_frame_cpu.slot_fence_wait.max, ms(7));
        assert_eq!(snapshot.display_frame_cpu.acquire_image.max, ms(2));
        assert_eq!(
            snapshot.display_frame_cpu.submit.samples, 0,
            "чужие стадии не затронуты"
        );
        assert_eq!(snapshot.encoder.acquire_taken.samples, 1);
        assert_eq!(
            snapshot.encoder.acquire_no_free_image.samples, 2,
            "исходы считаются раздельно"
        );
        assert_eq!(snapshot.encoder.acquire_no_free_image.max, ms(4));
        assert_eq!(snapshot.video_step_cpu.step.max, ms(5));
    }

    #[test]
    fn wake_distribution_buckets_steps_per_wake() {
        let recorder = PathTimingRecorder::default();
        recorder.note_video_wake(2, 2);
        recorder.note_video_wake(0, 0);
        recorder.note_video_wake(7, 9);
        let snapshot = recorder.snapshot();
        assert_eq!(
            snapshot.distributions.steps_per_wake_thread_loop,
            [1, 0, 1, 0, 1],
            "0 и 2 шага — свои корзины, 9 шагов — корзина «4+»"
        );
        assert_eq!(
            snapshot.distributions.queued_frames_at_wake,
            [1, 0, 1, 1],
            "7 кадров — корзина «3+»"
        );
        assert_eq!(snapshot.video_step_cpu.steps_submitted, 11);
    }

    #[test]
    fn route_counters_split_direct_steps_from_each_through_chain_reason_and_reset_with_the_window() {
        let recorder = PathTimingRecorder::default();
        for _ in 0..3 {
            recorder.note_encoder_route(StepRoute::Direct);
        }
        recorder.note_encoder_route(StepRoute::ThroughChainImage(ThroughChainReason::FrontCameraIsBaseLayer));
        recorder.note_encoder_route(StepRoute::ThroughChainImage(ThroughChainReason::FrontCameraIsBaseLayer));
        recorder.note_encoder_route(StepRoute::ThroughChainImage(ThroughChainReason::NoFileFrame));
        let routes = recorder.snapshot().encoder_routes;
        assert_eq!(routes.direct, 3);
        assert_eq!(routes.through_chain_for(ThroughChainReason::FrontCameraIsBaseLayer), 2);
        assert_eq!(routes.through_chain_for(ThroughChainReason::NoFileFrame), 1);
        assert_eq!(routes.through_chain_for(ThroughChainReason::RelativeQuarterTurn), 0);
        assert_eq!(
            routes.file_frame_steps(),
            5,
            "шаг без кадра файла в знаменатель не входит"
        );
        recorder.start_window();
        assert_eq!(recorder.snapshot().encoder_routes, EncoderRouteCounters::default());
    }

    #[test]
    fn the_phone_surface_with_eighteen_of_eighteen_images_lets_the_app_hold_one_and_the_product_reserve_gives_three() {
        let facts_with = |granted_image_count| EncoderSurfaceFacts {
            min_image_count: 18,
            max_image_count: 0,
            granted_image_count,
            image_count_request: crate::config::EncoderImageCount::default(),
            supports_color_attachment: true,
            supports_storage: true,
            supports_transfer_dst: true,
            supports_sampled: true,
            supported_usage_bits: 0,
            direct_write: super::super::status::EncoderDirectWriteFacts::NotReported,
        };
        assert_eq!(
            facts_with(18).simultaneously_held_images(),
            1,
            "прежний запрос: 18 из 18"
        );
        let reserve = crate::config::PRODUCT_ENCODER_IMAGE_RESERVE;
        assert_eq!(facts_with(18 + reserve).simultaneously_held_images(), 1 + reserve);
        assert!(facts_with(18).lacks_product_image_reserve(), "18 из 18: запаса нет");
        assert!(!facts_with(18 + reserve).lacks_product_image_reserve());
    }

    #[test]
    fn attach_timing_is_numbered_per_attach_and_survives_a_new_window() {
        let recorder = PathTimingRecorder::default();
        assert_eq!(recorder.snapshot().encoder.attach, None, "кодер ещё не подключался");
        recorder.record_encoder_attach(EncoderAttachTiming {
            command_to_installed: ms(420),
            ..EncoderAttachTiming::default()
        });
        recorder.record_encoder_attach(EncoderAttachTiming {
            command_to_installed: ms(310),
            install_on_render_thread: Duration::from_micros(300),
            ..EncoderAttachTiming::default()
        });
        recorder.start_window();
        let attach = recorder.snapshot().encoder.attach.expect("замер пережил окно");
        assert_eq!(attach.attach_number, 2, "номер растёт на каждое подключение");
        assert_eq!(attach.command_to_installed, ms(310), "хранится последнее подключение");
        assert_eq!(attach.install_on_render_thread, Duration::from_micros(300));
    }

    #[test]
    fn start_window_forgets_samples_and_counters_but_keeps_surface_facts() {
        let recorder = PathTimingRecorder::default();
        let facts = EncoderSurfaceFacts {
            min_image_count: 3,
            max_image_count: 8,
            granted_image_count: 5,
            image_count_request: crate::config::EncoderImageCount::default(),
            supports_color_attachment: true,
            supports_storage: false,
            supports_transfer_dst: true,
            supports_sampled: false,
            supported_usage_bits: 0x15,
            direct_write: super::super::status::EncoderDirectWriteFacts::NotReported,
        };
        recorder.set_encoder_surface_facts(facts);
        recorder.record_step_cpu(ms(90));
        recorder.record_frame_wait_at_step_start(ms(30));
        recorder.note_queue_overflow_frames(4);
        recorder.note_display_frame_started();
        recorder.note_display_frame_suppressed();
        recorder.note_video_wake(1, 1);
        recorder.start_window();
        recorder.record_step_cpu(ms(2));
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.video_step_cpu.step.samples, 1);
        assert_eq!(snapshot.video_step_cpu.step.max, ms(2), "старых 90 мс в новом окне нет");
        assert_eq!(snapshot.video_step_cpu.queue_overflow_frames, 0);
        assert_eq!(snapshot.video_step_cpu.steps_submitted, 0);
        assert_eq!(snapshot.display_frame_cpu.frames_started, 0);
        assert_eq!(snapshot.display_frame_cpu.frames_display_suppressed, 0);
        assert_eq!(snapshot.display_frame_cpu.ticks_skipped_screen_busy, 0);
        assert_eq!(snapshot.distributions.frame_wait_at_step_start.samples, 0);
        assert_eq!(
            snapshot.distributions.steps_per_wake_thread_loop, [0; 5],
            "окно обнуляет и распределение шагов"
        );
        assert_eq!(
            snapshot.encoder.surface,
            Some(facts),
            "свойство устройства окном не сбрасывается"
        );
    }

    #[test]
    fn step_gpu_sample_without_a_copy_does_not_pollute_the_compose_summary() {
        let recorder = PathTimingRecorder::default();
        recorder.record_step_gpu(StepGpuSample {
            denoise_align: ms(3),
            isp_warp: ms(4),
            encoder_compose: None,
            step_total: ms(8),
        });
        recorder.record_step_gpu(StepGpuSample {
            denoise_align: ms(3),
            isp_warp: ms(4),
            encoder_compose: Some(ms(1)),
            step_total: ms(9),
        });
        let gpu = recorder.snapshot().video_step_gpu;
        assert_eq!(gpu.step_total.samples, 2);
        assert_eq!(gpu.encoder_compose.samples, 1);
        assert_eq!(gpu.encoder_compose.max, ms(1));
    }
}
