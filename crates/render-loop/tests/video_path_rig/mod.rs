//! Общие шаги тестов видеопути (D1): спецификация взвода, взвод, подключение кодера, стоп и снятие взвода.
//!
//! Подключается `#[path]`-модулем в тесты `vulkan_video_*.rs`; часть помощников нужна не каждому тесту.

#![allow(dead_code, reason = "общий модуль тестов: каждый тест берёт своё подмножество")]

use shell_contract::time_source::{SystemTimeSource, TimeSource};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
};

use raw_frame_stream::RawFrameStream;
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    DualCamArm, EncoderAttachRequest, RecordBoundary, StabilizationMarginCells, StabilizationRequest, VideoArmSpec,
    VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VideoProbeSinkBackend, VulkanDisplayBackend};
use shell_contract::surface::NativeSurface;
use video_contract::{VideoFps, VideoSourceFrame};

use super::support::{Journal, fake_surface};

pub mod held_limit;
pub mod writer_backpressure;

/// Граница старта «с любого кадра» (все кадры стендов позже неё).
pub const START_AT_ANY_FRAME: RecordBoundary = RecordBoundary::from_nanos(0);

/// Спецификация взвода без стабилизации, запаса и второй камеры.
pub fn arm_spec(
    extent: VideoProbeTargetExtent,
    color_mode: VideoProbeColorMode,
    fps: VideoFps,
    chain_mode: VideoProbeChainMode,
) -> VideoArmSpec {
    VideoArmSpec {
        target_extent: extent,
        source_frame: VideoSourceFrame::MatchesFile,
        fps,
        color_mode,
        chain_mode,
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization: StabilizationRequest::Off,
        dual_cam: DualCamArm::Off,
        framing: video_stabilization::FramingPolicy::FullFieldOfView,
    }
}

/// Взводит видеопуть и проверяет, что взвод принят.
pub fn arm(backend: &mut VulkanDisplayBackend, spec: VideoArmSpec) {
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Arm(spec)),
        VideoProbeCommandOutcome::Applied
    );
}

/// Взвод + подставной приёмник кодера (вместо настоящей `Surface`) со стартом `starts_at`.
///
/// Приёмник оборачивается в [`held_limit::HeldImagesLimit`] с пределом телефона при запасе продукта
/// ([`held_limit::PRODUCT_HELD_IMAGES`]): стенд видит дефекты, которых headless RADV не показывает. Сценарии, которым
/// нужна одна картинка (поверхность без запаса: телефон 18 из 18), задают предел явно: [`arm_and_attach_sink_holding`]
/// с [`held_limit::PHONE_HELD_IMAGES`]. Переменная окружения `FASTICAMERA_TEST_HELD_IMAGES` подменяет предел всех
/// стендов (диагностика: прогнать весь набор «как на телефоне без запаса»).
pub fn arm_and_attach_sink(
    backend: &mut VulkanDisplayBackend,
    spec: VideoArmSpec,
    sink: Box<dyn VideoProbeSinkBackend>,
    starts_at: RecordBoundary,
) {
    arm_and_attach_sink_holding(backend, spec, sink, starts_at, held_limit::default_held_images());
}

/// То же, что [`arm_and_attach_sink`], но с явным числом одновременно удержанных картинок (`held_limit`).
pub fn arm_and_attach_sink_holding(
    backend: &mut VulkanDisplayBackend,
    spec: VideoArmSpec,
    sink: Box<dyn VideoProbeSinkBackend>,
    starts_at: RecordBoundary,
    held_limit: usize,
) -> std::sync::Arc<Mutex<held_limit::HeldImagesLog>> {
    let (sink, held) = held_limit::HeldImagesLimit::new(sink, held_limit);
    arm(backend, spec);
    assert_eq!(
        backend.attach_video_encoder_sink_for_test(
            Box::new(sink),
            starts_at,
            spec.orientation_hint().unwrap_or_default()
        ),
        VideoProbeCommandOutcome::Applied
    );
    held
}

/// Подключение кодера настоящей командой `AttachEncoder` (headless swapchain на ПК). Цель строится на служебном
/// потоке, поэтому команда отвечает `AttachInFlight`; стенд доводит подключение до итога так же, как это делают
/// пробуждения потока рендера, и возвращает итог (`Applied`, отказ цели или отмена). Отказы самой команды
/// (`SpecMismatch`, `AlreadyAttached`, нет взвода) приходят сразу.
pub fn attach_encoder_command(
    backend: &mut VulkanDisplayBackend,
    journal: &Arc<Journal>,
    surface_id: u64,
    spec: &VideoArmSpec,
    starts_at: RecordBoundary,
) -> VideoProbeCommandOutcome {
    attach_encoder_surface(backend, fake_surface(journal, surface_id), spec, starts_at)
}

/// То же с готовой поверхностью (например, окно с приёмником готовых кадров).
pub fn attach_encoder_surface(
    backend: &mut VulkanDisplayBackend,
    surface: NativeSurface,
    spec: &VideoArmSpec,
    starts_at: RecordBoundary,
) -> VideoProbeCommandOutcome {
    let answer = backend.apply_video_probe_command(VideoProbeCommand::AttachEncoder(EncoderAttachRequest {
        surface,
        expected: spec.encoder_format(),
        starts_at,
        file_orientation: spec.orientation_hint().unwrap_or_default(),
    }));
    settle_attach(backend, answer)
}

/// Доводит принятое подключение кодера до итога: пробуждения потока (`run_video_steps`) опрашивают служебный поток и
/// устанавливают готовый приёмник. Ответ, который уже итог, возвращается как есть. Не дольше 10 с.
pub fn settle_attach(backend: &mut VulkanDisplayBackend, answer: VideoProbeCommandOutcome) -> VideoProbeCommandOutcome {
    if answer != VideoProbeCommandOutcome::AttachInFlight {
        return answer;
    }
    for _ in 0..10_000 {
        let now = SystemTimeSource.monotonic().expect("монотонные часы читаются");
        backend.run_video_steps(now);
        if let Some(record) = backend
            .drain_finished_video_probe_commands()
            .into_iter()
            .find(|record| record.kind == render_loop::viewfinder::VideoProbeCommandKind::AttachEncoder)
        {
            return record.outcome;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("подключение кодера не завершилось за 10 с");
}

/// Стоп с границей `ends_at` и снятие взвода (как старый `Detach` приложения). Снятие идёт по частям на пробуждениях
/// потока (FixB2 #14), поэтому стенд доводит его до конца, как это делает поток рендера.
pub fn stop_and_disarm(backend: &mut VulkanDisplayBackend, ends_at: RecordBoundary) {
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::DetachEncoder { ends_at }),
        VideoProbeCommandOutcome::Applied
    );
    disarm_and_settle(backend);
}

/// Команда `Disarm` и пробуждения потока (`run_video_steps`) до фазы `Disarmed`: так поток рендера доводит снятие.
pub fn disarm_and_settle(backend: &mut VulkanDisplayBackend) {
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Disarm),
        VideoProbeCommandOutcome::Applied
    );
    settle_disarm(backend);
}

/// Пробуждения потока до фазы `Disarmed` (не больше ~4 с): `Disarm` принят, а разбор идёт по частям.
pub fn settle_disarm(backend: &mut VulkanDisplayBackend) {
    for _ in 0..2_000 {
        let disarmed = backend.diagnostics().viewfinder.is_none_or(|diagnostics| {
            diagnostics.video_probe.phase == render_loop::viewfinder::VideoPathPhase::Disarmed
        });
        if disarmed {
            return;
        }
        let now = SystemTimeSource.monotonic().expect("монотонные часы читаются");
        backend.run_video_steps(now);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("снятие взвода не завершилось за 4 с пробуждений");
}

/// Сколько ждать, пока поток рендера стенда разберёт очередь видоискателя: щедрый предел на самую нагруженную машину.
/// Это не срок, который тест проверяет, а защита от зависания: в норме очередь пустеет за десятки миллисекунд.
const QUEUE_DRAIN_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Пробуждения потока рендера (`wake`) до тех пор, пока очередь видоискателя не опустеет (`viewfinder_queued == 0`).
///
/// Зачем. «Поток рендера успевает за камерой» в стенде нельзя выражать паузой между кадрами: сколько кадров поток
/// разберёт за пробуждение, зависит от того, как быстро GPU освобождает слоты шагов, то есть от нагрузки машины.
/// Тест, чья точная арифметика потерь предполагает «очередь к приходу следующего кадра пуста», ждёт именно этого
/// наблюдаемого состояния. Возвращает число сделанных пробуждений. Не дольше [`QUEUE_DRAIN_LIMIT`]: очередь, которая
/// не пустеет (кодер занят, слотов нет), — провал теста с диагностикой, а не бесконечное ожидание.
pub fn wake_until_viewfinder_queue_is_empty(stream: &RawFrameStream, mut wake: impl FnMut()) -> usize {
    let started = std::time::Instant::now();
    let mut wakes = 0;
    while stream.counters().viewfinder_queued > 0 {
        assert!(
            started.elapsed() < QUEUE_DRAIN_LIMIT,
            "очередь видоискателя не опустела за {QUEUE_DRAIN_LIMIT:?} ({wakes} пробуждений): {:?}",
            stream.counters()
        );
        wake();
        wakes += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    wakes
}

/// Что подставной кодер увидел: метки показанных кадров и окна источника каждой компоновки.
#[derive(Debug, Default)]
pub struct EncoderLog {
    /// `(present_id, pts)` каждого кадра, принятого `queue_present`.
    pub presented: Vec<(u32, i64)>,
    /// Окно источника и размытие каждой компоновки, в порядке показа.
    pub composed_windows: Vec<(SourceWindow, f32)>,
    /// Приёмник отпущен.
    pub detached: bool,
    /// Сколько раз тестовый headless WSI ответил «занят» без сценария (повторено).
    pub wsi_spurious_busy: usize,
    /// Сколько раз конвейер попросил картинку кодера (вызовы `acquire_nonblocking` подставного кодера).
    pub acquire_requests: usize,
}

/// Сколько раз подставной кодер повторяет ложный `NOT_READY` тестового WSI.
const WSI_SPURIOUS_RETRIES: usize = 20;

/// Ворота «кодер занят», которыми тест управляет по СОБЫТИЯМ сценария (после такого-то кадра камеры), а не по числу
/// вызовов `acquire`.
///
/// Сценарий `busy_on` у [`RecordingSink`] привязан к номерам вызовов `acquire`, а число вызовов на один кадр камеры
/// зависит от скорости машины: проход стенда повторяется, пока показ экрана ждёт GPU
/// ([`super::vulkan_support::repeat_pass_while_previous_screen_frame_is_pending`]), и под чужой нагрузкой те же 14
/// «занятых» вызовов кончаются за меньшее число кадров. Ворота закрывает и открывает тест: пока закрыты, кодер не
/// отдаёт ни одной картинки, сколько бы раз его ни спросили.
#[derive(Clone, Debug, Default)]
pub struct EncoderBusyGate(Arc<AtomicBool>);

impl EncoderBusyGate {
    /// Кодер «занят»: каждый `acquire` отвечает `Busy`.
    pub fn hold_encoder_busy(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Кодер освободился: `acquire` снова отдаёт картинки.
    pub fn release_encoder(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    fn is_encoder_busy(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Подставной кодер поверх настоящего headless `VideoEncoderSurfaceTarget` со сценарием `Busy`: `busy_on`
/// — номера вызовов `acquire` (с 1), на которых кодер «занят»; [`EncoderBusyGate`] — «занят», пока тест держит ворота.
pub struct RecordingSink {
    real: Option<VideoEncoderSurfaceTarget>,
    extent: VideoProbeTargetExtent,
    busy_on: Vec<usize>,
    busy_gate: EncoderBusyGate,
    /// Режим «кодер занят от неслитых пакетов» (выключен, пока тест его не включил).
    writer_backpressure: Option<writer_backpressure::UnmergedPacketLimit>,
    acquire_calls: usize,
    pending: VecDeque<(SourceWindow, f32)>,
    log: Arc<Mutex<EncoderLog>>,
}

impl RecordingSink {
    /// Приёмник размера `extent` (SDR) с полосами под все шаги видео.
    pub fn new(
        context: &GpuContext,
        extent: VideoProbeTargetExtent,
        busy_on: Vec<usize>,
    ) -> (Self, Arc<Mutex<EncoderLog>>) {
        let target = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: extent.width,
                height: extent.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            VIDEO_ENCODER_LANES,
        )
        .expect("headless VideoEncoderSurfaceTarget::attach");
        let log = Arc::new(Mutex::new(EncoderLog::default()));
        (
            Self {
                real: Some(target),
                extent,
                busy_on,
                busy_gate: EncoderBusyGate::default(),
                writer_backpressure: None,
                acquire_calls: 0,
                pending: VecDeque::new(),
                log: Arc::clone(&log),
            },
            log,
        )
    }
}

impl RecordingSink {
    /// Включает обратное давление записи: приёмник отвечает «занят», пока поток записи не забрал выданные пакеты
    /// (см. [`writer_backpressure`]). Без вызова приёмник ведёт себя как раньше.
    pub fn with_writer_backpressure(mut self, limit: writer_backpressure::UnmergedPacketLimit) -> Self {
        self.writer_backpressure = Some(limit);
        self
    }

    /// Ворота «кодер занят» этого приёмника (открыты, пока тест их не закрыл). Берутся ДО передачи приёмника бэкенду.
    pub fn busy_gate(&self) -> EncoderBusyGate {
        self.busy_gate.clone()
    }
}

impl VideoProbeSinkBackend for RecordingSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.extent
    }

    fn display_timing_supported(&self) -> bool {
        self.real
            .as_ref()
            .is_some_and(|target| target.info().display_timing_supported)
    }

    fn acquire_nonblocking(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        self.acquire_calls += 1;
        self.log.lock().expect("log").acquire_requests = self.acquire_calls;
        if self.busy_on.contains(&self.acquire_calls) || self.busy_gate.is_encoder_busy() {
            return Ok(VideoEncoderAcquire::Busy);
        }
        if let Some(limit) = &self.writer_backpressure {
            let presented = self.log.lock().expect("log").presented.len();
            if limit.encoder_is_busy(presented) {
                return Ok(VideoEncoderAcquire::Busy);
            }
        }
        // Headless WSI Mesa (RADV) отвечает `NOT_READY` на каждый 32-й acquire, даже когда все картинки
        // свободны и GPU простаивает. Проверено отдельным экспериментом только на `gpu-vulkan`, без
        // render-loop: acquire → пустой сабмит → `wait_idle` → present, 200 раз, `Busy` на 32, 64, 96…
        // Это свойство тестового WSI, а не обратное давление кодера. Подставной кодер повторяет такой
        // acquire и считает повторы, чтобы `Busy` в тестах был только сценарным.
        let target = self.real.as_mut().expect("target");
        for _ in 0..WSI_SPURIOUS_RETRIES {
            match target.acquire_nonblocking(lane)? {
                VideoEncoderAcquire::Busy => {
                    self.log.lock().expect("log").wsi_spurious_busy += 1;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                ready => return Ok(ready),
            }
        }
        target.acquire_nonblocking(lane)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.record_compose_with_view(
            command_buffer,
            acquired,
            source,
            source_window,
            &CompositeViewOptions::PASSTHROUGH,
        )
    }

    fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        self.pending.push_back((source_window, view.blur_radius_px));
        self.real.as_mut().expect("target").record_compose_with_view(
            command_buffer,
            acquired,
            source,
            source_window,
            view,
        )
    }

    fn collect_slot(&mut self, lane: usize) -> Result<(), GpuError> {
        self.real.as_mut().expect("target").collect_slot(lane)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let result = self
            .real
            .as_mut()
            .expect("target")
            .queue_present(acquired, present_id, sensor_timestamp_ns);
        if result.is_ok() {
            let mut log = self.log.lock().expect("log");
            if let Some(composed) = self.pending.pop_front() {
                log.composed_windows.push(composed);
            }
            log.presented.push((present_id, sensor_timestamp_ns));
        }
        result
    }

    fn build_stages(&self) -> Option<render_loop::path_timing::EncoderTargetBuildStages> {
        self.real.as_ref().map(|target| target.info().attach_timings.into())
    }

    fn mark_acquire_tainted(&mut self) {
        self.pending.clear();
        if let Some(real) = self.real.as_mut() {
            real.mark_acquire_tainted();
        }
    }

    fn detach(mut self: Box<Self>) -> Result<(), String> {
        self.log.lock().expect("log").detached = true;
        if let Some(real) = self.real.take() {
            real.detach().map(|_| ()).map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

/// Кадр экрана стенда ВМЕСТЕ с шагами видео перед ним.
///
/// В бою шаги видео запускает не кадр экрана, а поток рендера: по приходу кадра камеры и по готовности GPU
/// (`RenderWorker`), поэтому `DisplayBackend::render_and_present` их больше не выполняет. Стенды без потока
/// эмулируют один проход потока: сначала `run_video_steps`, потом кадр экрана - так же, как поток делает на тике.
pub trait RenderWithVideoSteps: DisplayBackend {
    /// Шаги по реальным монотонным часам (как в бою), затем кадр экрана.
    fn render_with_video_steps(
        &mut self,
        timing: render_loop::backend::FrameTiming,
    ) -> render_loop::backend::PresentOutcome {
        super::vulkan_support::repeat_pass_while_previous_screen_frame_is_pending(self, |backend| {
            let now = SystemTimeSource.monotonic().expect("монотонные часы читаются");
            backend.run_video_steps(now);
            backend.render_and_present(timing)
        })
    }

    /// Шаги по времени показа кадра стенда (синтетические часы): сроки заполнителя переворота и хвоста стопа, измеряемые
    /// секундами, проходят без сна - шаги и показ живут на одной шкале времени.
    fn render_with_video_steps_at_presentation_time(
        &mut self,
        timing: render_loop::backend::FrameTiming,
    ) -> render_loop::backend::PresentOutcome {
        super::vulkan_support::repeat_pass_while_previous_screen_frame_is_pending(self, |backend| {
            backend.run_video_steps(timing.target.expected_present);
            backend.render_and_present(timing)
        })
    }
}

impl<B: DisplayBackend> RenderWithVideoSteps for B {}
