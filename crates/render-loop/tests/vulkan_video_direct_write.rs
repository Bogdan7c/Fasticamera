//! Прямая запись видео-ISP в картинку кодера (блок P2 сессии video 11a) на настоящем `VulkanDisplayBackend`
//! (RADV, headless swapchain кодера):
//! * при политике `Direct` каждый кадр файла идёт прямой записью: счётчик маршрута равен числу кадров, проход
//!   переноса не записывался ни разу, а кодер получил все кадры с их метками;
//! * политика `Copy` возвращает прежний путь: те же кадры идут переносом, причина названа `disabled_by_switch`;
//! * отказ приёмника отдать картинку под запись не ломает запись: кадры идут переносом с причиной
//!   `direct_write_unavailable`, ни один не потерян;
//! * все три значения переключателя `encoder_write` работают (`direct`, `copy_with_storage_usage`, `copy`);
//! * половинное превью (`preview_scale = always_half`): экран показывает картинку вдвое меньше, но с теми же цветами,
//!   что полное превью; кадры файла по-прежнему идут прямой записью;
//! * фото во время записи при половинном превью заказывает полную картинку у шага, который всё равно пишет прямо:
//!   прохода переноса нет, пайплайны за запись не создаются, ни один кадр файла не потерян.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::live_objects::LiveObjectKind;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, EncoderDirectImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError,
    VideoEncoderSurfaceTarget,
};
use render_loop::backend::{DisplayBackend, PresentOutcome};
use render_loop::config::{
    DisplayColorConfig, EncoderWritePolicy, PreviewScalePolicy, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig,
    WhiteBalanceConfig,
};
use render_loop::path_timing::{AppliedPreviewScale, ThroughChainReason, VideoPathTiming};
use render_loop::viewfinder::{
    RecordBoundary, StillResponder, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeTargetExtent, VideoStillAnswer, VideoStillFormat, VideoStillRequest,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VideoProbeSinkBackend};
use video_contract::{PhotoFrameShape, VideoFps, VideoSourceFrame, chain_extent_for_source_frame};
use video_path_rig::held_limit::PHONE_HELD_IMAGES;
use video_path_rig::{EncoderLog, arm_and_attach_sink, arm_and_attach_sink_holding, arm_spec, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
const FRAMES: usize = 12;
const WAKE_SPACING: Duration = Duration::from_millis(2);

/// Как подставной кодер отвечает на просьбу «отдай картинку под прямую запись».
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectWriteBehaviour {
    /// Отдаёт настоящую картинку swapchain (если поверхность позволяет).
    Honest,
    /// Приёмник заявляет, что умеет, но отдать картинку не может (ошибка при выдаче).
    RefusesToHandOverTheImage,
}

/// Приёмник и общие с ним счётчик проходов переноса и журнал кодера.
type SinkParts = (DirectCapableSink, Arc<Mutex<usize>>, Arc<Mutex<EncoderLog>>);

/// Цветовой режим записи (определяет формат картинок кодера: 8 бит SDR или 10 бит HLG/LOG).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColourCase {
    Sdr8,
    Hlg10,
    LogAcescct10,
}

impl ColourCase {
    fn encoder_mode(self) -> VideoEncoderColorMode {
        match self {
            Self::Sdr8 => VideoEncoderColorMode::EightBitSdr,
            Self::Hlg10 => VideoEncoderColorMode::TenBitHlg,
            Self::LogAcescct10 => VideoEncoderColorMode::TenBitLog,
        }
    }

    fn probe_mode(self) -> VideoProbeColorMode {
        match self {
            Self::Sdr8 => VideoProbeColorMode::Sdr8,
            Self::Hlg10 => VideoProbeColorMode::Hlg10,
            Self::LogAcescct10 => VideoProbeColorMode::LogAcescct10,
        }
    }
}

/// Подставной кодер поверх настоящего headless `VideoEncoderSurfaceTarget` с запросом `STORAGE`.
struct DirectCapableSink {
    target: Option<VideoEncoderSurfaceTarget>,
    behaviour: DirectWriteBehaviour,
    composes_recorded: Arc<Mutex<usize>>,
    log: Arc<Mutex<EncoderLog>>,
}

impl DirectCapableSink {
    fn new(context: &GpuContext, behaviour: DirectWriteBehaviour, color: ColourCase) -> Option<SinkParts> {
        // Headless swapchain RADV отдаёт только 8-битные форматы: 10-битный режим здесь собрать нельзя (`None`), а его
        // равенство прежнему пути доказывает тест `isp-vulkan` на самой записи видео-ISP.
        let target = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: ENCODER_EXTENT.width,
                height: ENCODER_EXTENT.height,
            },
            color.encoder_mode(),
            VIDEO_ENCODER_LANES,
        )
        .ok()?;
        let composes = Arc::new(Mutex::new(0));
        let log = Arc::new(Mutex::new(EncoderLog::default()));
        Some((
            Self {
                target: Some(target),
                behaviour,
                composes_recorded: Arc::clone(&composes),
                log: Arc::clone(&log),
            },
            composes,
            log,
        ))
    }

    fn target(&mut self) -> &mut VideoEncoderSurfaceTarget {
        self.target.as_mut().expect("target")
    }
}

impl VideoProbeSinkBackend for DirectCapableSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        ENCODER_EXTENT
    }

    fn display_timing_supported(&self) -> bool {
        false
    }

    fn acquire_nonblocking(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        // Headless WSI Mesa отвечает `NOT_READY` на каждый 32-й acquire без причины: повторяем, как `RecordingSink`.
        for _ in 0..20 {
            match self.target().acquire_nonblocking(lane)? {
                VideoEncoderAcquire::Busy => std::thread::sleep(Duration::from_millis(1)),
                ready => return Ok(ready),
            }
        }
        self.target().acquire_nonblocking(lane)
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
        *self.composes_recorded.lock().expect("счётчик") += 1;
        self.target()
            .record_compose_with_view(command_buffer, acquired, source, source_window, view)
    }

    fn collect_slot(&mut self, lane: usize) -> Result<(), GpuError> {
        self.target().collect_slot(lane)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let result = self.target().queue_present(acquired, present_id, sensor_timestamp_ns);
        if result.is_ok() {
            self.log
                .lock()
                .expect("log")
                .presented
                .push((present_id, sensor_timestamp_ns));
        }
        result
    }

    fn mark_acquire_tainted(&mut self) {
        if let Some(target) = self.target.as_mut() {
            target.mark_acquire_tainted();
        }
    }

    fn supports_direct_write(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|target| target.info().surface.direct_write.is_available())
    }

    fn direct_write_image(&mut self, acquired: AcquiredEncoderImage) -> Result<EncoderDirectImage, GpuError> {
        if self.behaviour == DirectWriteBehaviour::RefusesToHandOverTheImage {
            return Err(GpuError::InvalidState {
                what: "тестовый приёмник отказывается отдать картинку".to_owned(),
            });
        }
        self.target().direct_write_image(acquired)
    }

    fn detach(mut self: Box<Self>) -> Result<(), String> {
        self.log.lock().expect("log").detached = true;
        if let Some(target) = self.target.take() {
            target.detach().map(|_| ()).map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

fn bench_config(policy: EncoderWritePolicy, preview: PreviewScalePolicy) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        video_path_ab: VideoPathAbConfig {
            encoder_write: policy,
            preview_scale: preview,
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn unified_spec(color: ColourCase, source_frame: VideoSourceFrame) -> VideoArmSpec {
    VideoArmSpec {
        source_frame,
        ..arm_spec(
            ENCODER_EXTENT,
            color.probe_mode(),
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

/// Что прогоняется: переключатели, поведение приёмника и момент фото (в кадрах от начала; `None` — без фото).
#[derive(Clone, Copy)]
struct RunSetup {
    write: EncoderWritePolicy,
    preview: PreviewScalePolicy,
    behaviour: DirectWriteBehaviour,
    color: ColourCase,
    photo_after_frames: Option<usize>,
    /// Какой кадр камеры выдаёт цепочка: кадр файла или кадр фото (QuickTake из `PHOTO`: файл — центральное окно).
    source_frame: VideoSourceFrame,
}

impl RunSetup {
    fn new(write: EncoderWritePolicy) -> Self {
        Self {
            write,
            preview: PreviewScalePolicy::AlwaysFull,
            behaviour: DirectWriteBehaviour::Honest,
            color: ColourCase::Sdr8,
            photo_after_frames: None,
            source_frame: VideoSourceFrame::MatchesFile,
        }
    }
}

/// Результат прогона: сводка маршрутов, число записанных проходов переноса, журнал кодера, картинка «для показа»
/// и ответ на фото.
struct RunOutcome {
    timing: VideoPathTiming,
    composes: usize,
    presented: Vec<(u32, i64)>,
    direct_write_supported: bool,
    /// Картинка «для показа» после последнего кадра (размер и пиксели).
    display_picture: Option<render_loop::vulkan_backend::ViewfinderReadback>,
    /// Ответ на фото во время записи (`None` — фото не заказывали или ответа не было).
    photo: Option<VideoStillAnswer>,
    /// Сколько пайплайнов создано между подключением кодера и концом записи (на пути кадра их быть не должно).
    pipelines_created_during_recording: usize,
}

/// Прогоняет `FRAMES` кадров камеры через взведённый путь с подставным кодером и возвращает исход.
fn run_with(setup: RunSetup) -> Option<RunOutcome> {
    let mut bench = ViewfinderBench::start(&bench_config(setup.write, setup.preview), neutral_gray(), FRAMES)?;
    let (sink, composes, log) = DirectCapableSink::new(&bench.backend.context().clone(), setup.behaviour, setup.color)?;
    let direct_write_supported = sink.supports_direct_write();
    let context = bench.backend.context().clone();
    // Предел телефона без запаса (18 из 18: ОДНА удержанная картинка): прямая запись, фото в записи и QuickTake обязаны
    // работать на нём, а не только на поверхности с запасом.
    let held = arm_and_attach_sink_holding(
        &mut bench.backend,
        unified_spec(setup.color, setup.source_frame),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
        PHONE_HELD_IMAGES,
    );
    // Пайплайны видео-хвоста собраны при взводе; считаем только те, что появятся уже под кадрами записи.
    let pipelines_before = context.live_objects().count(LiveObjectKind::Pipeline);
    let mut frame_index = 0_u64;
    let mut photo_receiver = None;
    for index in 0..FRAMES {
        if setup.photo_after_frames == Some(index) {
            photo_receiver = Some(request_photo(&mut bench));
        }
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        let outcome: PresentOutcome = bench.backend.render_with_video_steps(timing(frame_index));
        let _ = outcome;
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let mut photo = None;
    for _ in 0..8 {
        let _ = bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    if let Some(receiver) = &photo_receiver {
        // Ответ на фото дозревает на пробуждениях без новых кадров: шаги не идут, фото обязано дожить до срока.
        let started = std::time::Instant::now();
        while photo.is_none() && started.elapsed() < Duration::from_millis(2_500) {
            let _ = bench.backend.render_with_video_steps(timing(frame_index));
            frame_index += 1;
            photo = receiver.try_recv().ok();
            std::thread::sleep(WAKE_SPACING);
        }
    }
    let pipelines_created_during_recording = context
        .live_objects()
        .count(LiveObjectKind::Pipeline)
        .saturating_sub(pipelines_before);
    let display_picture = bench.backend.read_video_output_image().expect("чтение картинки показа");
    let diagnostics = bench.backend.diagnostics();
    let timing = VideoPathTiming::from_parts(Default::default(), Default::default(), diagnostics.video_path_timing);
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    let composes = *composes.lock().expect("счётчик");
    let presented = log.lock().expect("log").presented.clone();
    let held = held.lock().expect("журнал ограничителя").clone();
    assert_eq!(
        held.held_now, 0,
        "ни одна захваченная картинка кодера не утекла: {held:?}"
    );
    assert!(held.max_held <= PHONE_HELD_IMAGES, "{held:?}");
    bench.finish();
    Some(RunOutcome {
        timing,
        composes,
        presented,
        direct_write_supported,
        display_picture,
        photo,
        pipelines_created_during_recording,
    })
}

/// Заказывает фото во время записи (JPEG) и возвращает получателя ответа.
fn request_photo(bench: &mut ViewfinderBench) -> std::sync::mpsc::Receiver<VideoStillAnswer> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let request = VideoStillRequest::new(
        VideoStillFormat::Jpeg,
        StillResponder::new(sender),
        std::time::Instant::now(),
    );
    let outcome = bench
        .backend
        .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(request));
    assert_eq!(outcome, VideoProbeCommandOutcome::Applied, "запрос фото принят");
    receiver
}

#[test]
fn the_direct_policy_writes_every_file_frame_straight_into_the_encoder_image_without_a_copy_pass() {
    let Some(run) = run_with(RunSetup::new(EncoderWritePolicy::Direct)) else {
        return;
    };
    if !run.direct_write_supported {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    let routes = run.timing.encoder_routes;
    assert_eq!(
        routes.direct, FRAMES as u64,
        "каждый кадр файла — прямая запись: {routes:?}"
    );
    assert_eq!(
        routes.through_chain_total(),
        0,
        "ни одного шага через картинку цепочки: {routes:?}"
    );
    assert_eq!(run.composes, 0, "проход переноса не записывался ни разу");
    assert_eq!(
        run.presented.iter().map(|(_, pts)| *pts).collect::<Vec<_>>(),
        (0..FRAMES).map(frame_timestamp).collect::<Vec<_>>(),
        "кодер получил все кадры с их метками сенсора"
    );
    assert_eq!(
        run.timing.video_step_gpu.encoder_compose.samples, 0,
        "стадия «компоновка в кодер» в прямых шагах не пишется"
    );
    assert!(run.timing.video_step_gpu.isp_warp.max > Duration::ZERO);
}

#[test]
fn the_copy_policy_keeps_the_old_path_and_names_why_no_step_went_direct() {
    let Some(run) = run_with(RunSetup::new(EncoderWritePolicy::Copy)) else {
        return;
    };
    let routes = run.timing.encoder_routes;
    assert_eq!(routes.direct, 0, "{routes:?}");
    assert_eq!(
        routes.through_chain_for(ThroughChainReason::DisabledBySwitch),
        FRAMES as u64,
        "{routes:?}"
    );
    assert_eq!(run.composes, FRAMES, "каждый кадр — проход переноса");
    assert_eq!(run.presented.len(), FRAMES);
    assert_eq!(run.timing.switches.encoder_write, EncoderWritePolicy::Copy);
}

#[test]
fn a_sink_that_cannot_hand_over_the_image_falls_back_to_the_copy_without_losing_frames() {
    let Some(run) = run_with(RunSetup {
        behaviour: DirectWriteBehaviour::RefusesToHandOverTheImage,
        ..RunSetup::new(EncoderWritePolicy::Direct)
    }) else {
        return;
    };
    if !run.direct_write_supported {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    let routes = run.timing.encoder_routes;
    assert_eq!(routes.direct, 0, "{routes:?}");
    assert_eq!(
        routes.through_chain_for(ThroughChainReason::DirectWriteUnavailable),
        FRAMES as u64,
        "{routes:?}"
    );
    assert_eq!(run.composes, FRAMES, "кадры дошли переносом");
    assert_eq!(run.presented.len(), FRAMES, "ни один кадр не потерян");
}

#[test]
fn copy_with_storage_usage_keeps_the_copy_path_and_names_the_switch() {
    let Some(run) = run_with(RunSetup::new(EncoderWritePolicy::CopyWithStorageUsage)) else {
        return;
    };
    let routes = run.timing.encoder_routes;
    assert_eq!(routes.direct, 0, "{routes:?}");
    assert_eq!(
        routes.through_chain_for(ThroughChainReason::DisabledBySwitch),
        FRAMES as u64,
        "{routes:?}"
    );
    assert_eq!(run.composes, FRAMES, "каждый кадр — проход переноса");
    assert_eq!(run.presented.len(), FRAMES);
    assert_eq!(
        run.timing.switches.encoder_write,
        EncoderWritePolicy::CopyWithStorageUsage
    );
}

/// Пиксели картинки показа: размер и первый пиксель (сцена однородная серая).
fn picture_facts(run: &RunOutcome) -> ((u32, u32), [f32; 3]) {
    let picture = run.display_picture.as_ref().expect("картинка показа есть");
    let first = picture.pixels.first().expect("пиксели");
    ((picture.width, picture.height), [first[0], first[1], first[2]])
}

#[test]
fn the_half_preview_is_half_the_size_with_the_colours_of_the_full_one_and_the_file_frames_still_go_direct() {
    let Some(full) = run_with(RunSetup::new(EncoderWritePolicy::Direct)) else {
        return;
    };
    let Some(half) = run_with(RunSetup {
        preview: PreviewScalePolicy::AlwaysHalf,
        ..RunSetup::new(EncoderWritePolicy::Direct)
    }) else {
        return;
    };
    if !half.direct_write_supported {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    assert_eq!(full.timing.applied_preview, AppliedPreviewScale::Full);
    assert_eq!(half.timing.applied_preview, AppliedPreviewScale::Half);
    assert_eq!(
        half.timing.encoder_routes.direct, FRAMES as u64,
        "{:?}",
        half.timing.encoder_routes
    );
    assert_eq!(half.composes, 0);
    let ((full_w, full_h), full_color) = picture_facts(&full);
    let ((half_w, half_h), half_color) = picture_facts(&half);
    assert_eq!(
        (half_w, half_h),
        (full_w / 2, full_h / 2),
        "превью вдвое меньше по каждой стороне"
    );
    for channel in 0..3 {
        assert!(
            (half_color[channel] - full_color[channel]).abs() <= 2.0 / 1023.0,
            "канал {channel}: цвет половинного превью {half_color:?} отличается от полного {full_color:?}"
        );
    }
    assert!(
        full_color.iter().any(|value| *value > 0.01),
        "картинка показа не чёрная: {full_color:?}"
    );
}

#[test]
fn a_photo_during_recording_with_half_preview_is_written_by_a_direct_step_that_also_writes_the_full_picture() {
    let Some(run) = run_with(RunSetup {
        preview: PreviewScalePolicy::AlwaysHalf,
        photo_after_frames: Some(FRAMES / 2),
        ..RunSetup::new(EncoderWritePolicy::Direct)
    }) else {
        return;
    };
    if !run.direct_write_supported {
        eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
        return;
    }
    let routes = run.timing.encoder_routes;
    // Тот же прогон без фото: общее число пайплайнов, появляющихся под кадрами, — отсчёт для сравнения.
    let Some(without_photo) = run_with(RunSetup {
        preview: PreviewScalePolicy::AlwaysHalf,
        photo_after_frames: None,
        ..RunSetup::new(EncoderWritePolicy::Direct)
    }) else {
        return;
    };
    assert_eq!(
        routes.direct, FRAMES as u64,
        "шаг с заказанным фото тоже прямой записью: {routes:?}"
    );
    assert_eq!(
        routes.through_chain_total(),
        0,
        "ни одного шага через картинку цепочки: {routes:?}"
    );
    assert_eq!(
        run.composes, 0,
        "проход переноса не записывался ни разу, в том числе для фото"
    );
    assert_eq!(run.presented.len(), FRAMES, "ни один кадр файла не потерян");
    // Единственный добавочный пайплайн — графический перенос кадра фото в RGBA (путь байтов фото, он создаётся на
    // первом фото). Набор хвоста с полной картинкой (десяток пайплайнов) собран при взводе, а не на шаге с фото.
    let created_by_photo = run
        .pipelines_created_during_recording
        .saturating_sub(without_photo.pipelines_created_during_recording);
    assert!(
        created_by_photo <= 1,
        "шаг с фото не компилирует пайплайны хвоста: появилось {created_by_photo}"
    );
    let photo = run
        .photo
        .expect("ответ на фото пришёл")
        .unwrap_or_else(|reason| panic!("фото отказано: {reason}"));
    assert_eq!(
        (photo.width, photo.height),
        (ENCODER_EXTENT.width, ENCODER_EXTENT.height),
        "фото в размере файла"
    );
    assert!(
        photo
            .rgba_bytes()
            .expect("JPEG-фото несёт пиксели")
            .iter()
            .any(|&byte| byte > 0),
        "фото не чёрное: в кадре серый сюжет"
    );
}

#[test]
fn a_quicktake_window_cut_from_the_photo_frame_is_written_directly_and_the_screen_keeps_the_whole_photo_frame() {
    let quicktake = VideoSourceFrame::PhotoFrame(PhotoFrameShape::FourByThree);
    let (chain_width, chain_height) =
        chain_extent_for_source_frame(ENCODER_EXTENT.width, ENCODER_EXTENT.height, quicktake).expect("размер цепочки");
    for (preview, expected_scale, divisor) in [
        (PreviewScalePolicy::AlwaysFull, AppliedPreviewScale::Full, 1),
        (PreviewScalePolicy::AlwaysHalf, AppliedPreviewScale::Half, 2),
    ] {
        let Some(run) = run_with(RunSetup {
            preview,
            source_frame: quicktake,
            ..RunSetup::new(EncoderWritePolicy::Direct)
        }) else {
            return;
        };
        if !run.direct_write_supported {
            eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
            return;
        }
        let routes = run.timing.encoder_routes;
        assert_eq!(
            routes.direct, FRAMES as u64,
            "вырезка 16:9 из кадра фото — прямая запись окна, а не перенос с подрезкой ({preview:?}): {routes:?}"
        );
        assert_eq!(routes.through_chain_total(), 0, "{routes:?}");
        assert_eq!(run.composes, 0, "проход переноса не записывался");
        assert_eq!(run.presented.len(), FRAMES, "ни один кадр файла не потерян");
        assert_eq!(run.timing.applied_preview, expected_scale);
        let ((width, height), colour) = picture_facts(&run);
        assert_eq!(
            (width, height),
            (chain_width / divisor, chain_height / divisor),
            "экран PHOTO читает кадр фото целиком (а не окно файла): {preview:?}"
        );
        assert!(
            colour.iter().any(|value| *value > 0.01),
            "картинка показа не чёрная: {colour:?}"
        );
    }
}

#[test]
fn a_second_recording_writes_directly_into_its_own_fresh_encoder_images_after_the_first_one_ended() {
    // Жизненный цикл: картинки swapchain первой записи уничтожены вместе с кодером; цепочка и экран второй записи не
    // держат на них ни ссылок, ни привязок (validation-слой на `finish` не должен найти обращений к мёртвым образам).
    let setup = RunSetup {
        preview: PreviewScalePolicy::AlwaysHalf,
        ..RunSetup::new(EncoderWritePolicy::Direct)
    };
    let Some(mut bench) = ViewfinderBench::start(&bench_config(setup.write, setup.preview), neutral_gray(), FRAMES * 2)
    else {
        return;
    };
    let mut frame_index = 0_u64;
    let mut direct_before = 0_u64;
    for round in 0..2_usize {
        let first = round * FRAMES;
        let (sink, composes, log) =
            DirectCapableSink::new(&bench.backend.context().clone(), setup.behaviour, setup.color)
                .expect("8-битный headless swapchain собирается всегда");
        if !sink.supports_direct_write() {
            eprintln!("пропуск: headless swapchain кодера не даёт STORAGE на этом устройстве");
            bench.finish();
            return;
        }
        arm_and_attach_sink(
            &mut bench.backend,
            unified_spec(setup.color, setup.source_frame),
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(first)),
        );
        for index in first..first + FRAMES {
            offer(
                &bench.stream,
                bench.epoch,
                frame_timestamp(index),
                i64::try_from(index).expect("index") + 1,
                &bench.returned,
            );
            let _ = bench.backend.render_with_video_steps(timing(frame_index));
            frame_index += 1;
            std::thread::sleep(WAKE_SPACING);
        }
        for _ in 0..8 {
            let _ = bench.backend.render_with_video_steps(timing(frame_index));
            frame_index += 1;
            std::thread::sleep(WAKE_SPACING);
        }
        let diagnostics = bench.backend.diagnostics();
        let routes = diagnostics.video_path_timing.encoder_routes;
        assert_eq!(
            routes.direct - direct_before,
            FRAMES as u64,
            "запись {round}: каждый кадр файла — прямая запись в свои картинки: {routes:?}"
        );
        direct_before = routes.direct;
        stop_and_disarm(
            &mut bench.backend,
            RecordBoundary::from_nanos(frame_timestamp(first + FRAMES - 1)),
        );
        assert_eq!(
            *composes.lock().expect("счётчик"),
            0,
            "запись {round}: переноса не было"
        );
        assert_eq!(
            log.lock().expect("log").presented.len(),
            FRAMES,
            "запись {round}: все кадры в кодере"
        );
        assert!(log.lock().expect("log").detached, "запись {round}: кодер отсоединён");
    }
    bench.finish();
}

#[test]
fn every_colour_mode_the_headless_surface_can_host_goes_direct_and_otherwise_writes_the_file_the_old_way() {
    for color in [ColourCase::Sdr8, ColourCase::Hlg10, ColourCase::LogAcescct10] {
        let Some(run) = run_with(RunSetup {
            color,
            ..RunSetup::new(EncoderWritePolicy::Direct)
        }) else {
            eprintln!("{color:?}: headless swapchain не даёт такого формата, режим пропущен");
            continue;
        };
        let routes = run.timing.encoder_routes;
        assert_eq!(
            run.presented.len(),
            FRAMES,
            "{color:?}: ни один кадр файла не потерян: {routes:?}"
        );
        if run.direct_write_supported {
            assert_eq!(
                routes.direct, FRAMES as u64,
                "{color:?}: каждый кадр прямой записью: {routes:?}"
            );
            assert_eq!(run.composes, 0, "{color:?}: проход переноса не записывался");
        } else {
            // Поверхность без STORAGE или формат без STORAGE_IMAGE: запись идёт прежним путём и причина названа.
            assert_eq!(routes.direct, 0, "{color:?}: {routes:?}");
            assert_eq!(
                routes.through_chain_for(ThroughChainReason::DirectWriteUnavailable),
                FRAMES as u64,
                "{color:?}: {routes:?}"
            );
            assert_eq!(run.composes, FRAMES, "{color:?}: кадры дошли переносом");
        }
    }
}

#[test]
fn the_copy_values_of_the_switch_ignore_the_preview_scale_and_keep_the_full_size_own_picture() {
    // `copy` и `copy_with_storage_usage` — прежнее поведение целиком: ни прямых пайплайнов, ни половинного превью, экран
    // читает собственную полноразмерную картинку, что бы ни просила политика превью.
    for write in [EncoderWritePolicy::Copy, EncoderWritePolicy::CopyWithStorageUsage] {
        let Some(run) = run_with(RunSetup {
            preview: PreviewScalePolicy::AlwaysHalf,
            ..RunSetup::new(write)
        }) else {
            return;
        };
        assert_eq!(run.timing.applied_preview, AppliedPreviewScale::NotChosen, "{write:?}");
        let ((width, height), _) = picture_facts(&run);
        assert_eq!(
            (width, height),
            (ENCODER_EXTENT.width, ENCODER_EXTENT.height),
            "{write:?}: экран читает полноразмерную картинку цепочки"
        );
        assert_eq!(run.composes, FRAMES, "{write:?}: каждый кадр — проход переноса");
        assert_eq!(run.timing.encoder_routes.direct, 0, "{write:?}");
    }
}
