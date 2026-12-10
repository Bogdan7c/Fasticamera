//! Прямая запись видео-ISP в картинку кодера (блок P2 сессии video 11a) на настоящем `VulkanDisplayBackend`
//! (RADV, headless swapchain кодера):
//! * при политике `Direct` каждый кадр файла идёт прямой записью: счётчик маршрута равен числу кадров, проход
//!   переноса не записывался ни разу, а кодер получил все кадры с их метками;
//! * политика `Copy` возвращает прежний путь: те же кадры идут переносом, причина названа `disabled_by_switch`;
//! * отказ приёмника отдать картинку под запись не ломает запись: кадры идут переносом с причиной
//!   `direct_write_unavailable`, ни один не потерян.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, EncoderDirectImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError,
    VideoEncoderSurfaceTarget,
};
use render_loop::backend::{DisplayBackend, PresentOutcome};
use render_loop::config::{
    DisplayColorConfig, EncoderWritePolicy, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::path_timing::{ThroughChainReason, VideoPathTiming};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VideoProbeSinkBackend};
use video_contract::VideoFps;
use video_path_rig::{EncoderLog, arm_and_attach_sink, arm_spec, stop_and_disarm};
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

/// Подставной кодер поверх настоящего headless `VideoEncoderSurfaceTarget` с запросом `STORAGE`.
struct DirectCapableSink {
    target: Option<VideoEncoderSurfaceTarget>,
    behaviour: DirectWriteBehaviour,
    composes_recorded: Arc<Mutex<usize>>,
    log: Arc<Mutex<EncoderLog>>,
}

impl DirectCapableSink {
    fn new(context: &GpuContext, behaviour: DirectWriteBehaviour) -> (Self, Arc<Mutex<usize>>, Arc<Mutex<EncoderLog>>) {
        let target = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: ENCODER_EXTENT.width,
                height: ENCODER_EXTENT.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            VIDEO_ENCODER_LANES,
        )
        .expect("headless VideoEncoderSurfaceTarget::attach");
        let composes = Arc::new(Mutex::new(0));
        let log = Arc::new(Mutex::new(EncoderLog::default()));
        (
            Self {
                target: Some(target),
                behaviour,
                composes_recorded: Arc::clone(&composes),
                log: Arc::clone(&log),
            },
            composes,
            log,
        )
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

fn bench_config(policy: EncoderWritePolicy) -> RenderLoopConfig {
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
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn unified_spec() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// Результат прогона: сводка маршрутов, число записанных проходов переноса и журнал кодера.
struct RunOutcome {
    timing: VideoPathTiming,
    composes: usize,
    presented: Vec<(u32, i64)>,
    direct_write_supported: bool,
}

/// Прогоняет `FRAMES` кадров камеры через взведённый путь с подставным кодером и возвращает исход.
fn run_with(policy: EncoderWritePolicy, behaviour: DirectWriteBehaviour) -> Option<RunOutcome> {
    let mut bench = ViewfinderBench::start(&bench_config(policy), neutral_gray(), FRAMES)?;
    let (sink, composes, log) = DirectCapableSink::new(&bench.backend.context().clone(), behaviour);
    let direct_write_supported = sink.supports_direct_write();
    arm_and_attach_sink(
        &mut bench.backend,
        unified_spec(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    for index in 0..FRAMES {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("index") + 1,
            &bench.returned,
        );
        let outcome: PresentOutcome = bench.backend.render_and_present(timing(frame_index));
        let _ = outcome;
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    for _ in 0..8 {
        let _ = bench.backend.render_and_present(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let diagnostics = bench.backend.diagnostics();
    let timing = VideoPathTiming::from_parts(Default::default(), Default::default(), diagnostics.video_path_timing);
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    let composes = *composes.lock().expect("счётчик");
    let presented = log.lock().expect("log").presented.clone();
    bench.finish();
    Some(RunOutcome {
        timing,
        composes,
        presented,
        direct_write_supported,
    })
}

#[test]
fn the_direct_policy_writes_every_file_frame_straight_into_the_encoder_image_without_a_copy_pass() {
    let Some(run) = run_with(EncoderWritePolicy::Direct, DirectWriteBehaviour::Honest) else {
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
    let Some(run) = run_with(EncoderWritePolicy::Copy, DirectWriteBehaviour::Honest) else {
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
    let Some(run) = run_with(
        EncoderWritePolicy::Direct,
        DirectWriteBehaviour::RefusesToHandOverTheImage,
    ) else {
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
