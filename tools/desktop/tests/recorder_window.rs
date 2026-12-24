//! Запись при экране в окне Wayland — ТОЛЬКО во вложенном композиторе (E153). Поверхность кодера не экран: окна у
//! неё нет ни в одном режиме, и кодер записи ПК (`sim-12`) обязан подключаться к рендеру, который рисует экран в
//! окно.
//!
//! Проверяется результат рендера: кодер подключён и активен, затем отключён. Камеры здесь нет, кадров в записи нет,
//! поэтому запись отменяется и не оставляет файла. Приём кадров и сам файл от режима экрана не зависят и проверены
//! без окна (`desktop-platform/tests/recorder_app.rs`).
//!
//! winit берёт композитор из переменных окружения процесса, поэтому окно создаёт дочерний процесс этой же
//! проверки с `WAYLAND_DISPLAY` вложенного KWin.
//!
//! Пропуск: `FASTICAMERA_SKIP_WINDOW_TESTS=1` (нет KWin) и `FASTICAMERA_SKIP_GPU_TESTS=1` (нет видеокарты).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use desktop_platform::app::camera::absent_camera_importer_factory;
use desktop_platform::event_link::EventLink;
use desktop_platform::recorder::{DesktopRecorderConfig, DesktopVideoRecorder, RecorderDirectories, RecordingState};
use desktop_platform::run_journal::RunJournal;
use desktop_platform::stubs::refusal::{CommandRefusals, PlatformFailureCounter};
use fasticamera_desktop::cli::RepoDefaults;
use fasticamera_desktop::test_dirs::ScratchDir;
use fasticamera_desktop::window::WaylandSurfaceWindow;
use gpu_vulkan::validation::ValidationMode;
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::config::RenderLoopConfig;
use render_loop::viewfinder::{
    DualCamArm, EncoderAttachRequest, RecordBoundary, StabilizationMarginCells, StabilizationRequest, VideoArmSpec,
    VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome,
    VideoProbeSinkDiagnostics, VideoProbeTargetExtent, WhiteLinks,
};
use render_loop::vulkan_backend::{VulkanBackendConfig, VulkanDisplayBackend};
use shell_contract::event_queue::{ShellQueueConfig, shell_event_channel};
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceSize};
use shell_contract::time_source::{SystemTimeSource, TimeSource};
use shell_contract::video_recorder::{
    VideoAudioTrackSpec, VideoCodecKind, VideoOutputTarget, VideoRecorderColor, VideoRecorderService, VideoRecorderSpec,
};
use support::nested_kwin::{NestedKwin, SKIP_WINDOW_ENV, tail_of};
use support::{SKIP_GPU_ENV, gpu_skip_allowed};
use video_contract::{VideoFps, VideoSourceFrame};
use video_stabilization::FramingPolicy;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::pump_events::EventLoopExtPumpEvents;
use winit::platform::wayland::EventLoopBuilderExtWayland;
use winit::window::{Window, WindowId};

const TEST_NAME: &str = "recording_starts_and_stops_while_the_screen_is_a_wayland_window";
/// Признак дочернего процесса, который открывает окно во вложенном KWin.
const CHILD_ENV: &str = "FASTICAMERA_RECORDER_WINDOW_CHILD";
/// Строка, по которой родитель видит, что дочерний процесс проверку действительно выполнил.
const CHILD_DONE_MARK: &str = "запись при экране в окне прошла";
/// Сколько ждём окно, подключение и отключение кодера (swapchain строится на служебном потоке).
const STEP_DEADLINE: Duration = Duration::from_secs(60);
const PUMP_SLICE: Duration = Duration::from_millis(10);
const SCREEN_SIZE: SurfaceSize = SurfaceSize {
    width_px: 540,
    height_px: 1206,
};
const FILE_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: 1280,
    height: 720,
};

#[derive(Default)]
struct WindowHost {
    window: Option<Arc<Window>>,
    configured: bool,
}

impl ApplicationHandler for WindowHost {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let window = event_loop
                .create_window(Window::default_attributes().with_title("fasticamera-recorder-test"))
                .expect("окно во вложенном KWin");
            self.window = Some(Arc::new(window));
        }
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _window: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::RedrawRequested | WindowEvent::Resized(_)) {
            self.configured = true;
        }
    }
}

/// Повторяет `step`, прокачивая окно, пока он не скажет «готово».
fn pump_until(event_loop: &mut EventLoop<()>, host: &mut WindowHost, what: &str, mut step: impl FnMut() -> bool) {
    let deadline = Instant::now() + STEP_DEADLINE;
    loop {
        event_loop.pump_app_events(Some(PUMP_SLICE), host);
        if step() {
            return;
        }
        assert!(Instant::now() < deadline, "не дождались: {what}");
    }
}

fn run_video_steps(backend: &mut VulkanDisplayBackend) -> VideoProbeSinkDiagnostics {
    let now = SystemTimeSource.monotonic().expect("монотонные часы");
    backend.run_video_steps(now);
    backend.diagnostics().viewfinder.expect("видоискатель").video_probe
}

fn arm_spec() -> VideoArmSpec {
    VideoArmSpec {
        target_extent: FILE_EXTENT,
        source_frame: VideoSourceFrame::MatchesFile,
        fps: VideoFps::Fps30,
        color_mode: VideoProbeColorMode::Sdr8,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization: StabilizationRequest::Off,
        dual_cam: DualCamArm::Off,
        framing: FramingPolicy::FullFieldOfView,
    }
}

fn recorder_spec() -> VideoRecorderSpec {
    VideoRecorderSpec {
        target: VideoOutputTarget::MediaStore {
            display_name: "window.mov".to_owned(),
            relative_path: "DCIM/Camera".to_owned(),
            mime_type: "video/quicktime".to_owned(),
        },
        width: FILE_EXTENT.width,
        height: FILE_EXTENT.height,
        fps: 30,
        bitrate_bps: 10_000_000,
        i_frame_interval_s: 1,
        orientation_hint_degrees: 0,
        codec: VideoCodecKind::Hevc,
        color: VideoRecorderColor::default(),
        audio: VideoAudioTrackSpec::ExternalMovLpcm {
            sample_rate_hz: 48_000,
            channel_count: 2,
            bits_per_sample: 24,
        },
        packet_journal: Default::default(),
        packet_journal_backend: Default::default(),
    }
}

/// Тело дочернего процесса: экран в окне, взвод, подключение кодера приёмника, отключение, остановка записи.
fn record_in_window() {
    let data = ScratchDir::new("recorder-window-run").expect("временная папка");
    let journal = RunJournal::open(data.path(), SystemTimeSource::shared()).expect("журнал");
    let (sender, _events) = shell_event_channel(ShellQueueConfig::default()).expect("очередь");
    let refusals = CommandRefusals::new(journal, EventLink::new(sender), PlatformFailureCounter::new());
    let encoder_config = DesktopRecorderConfig::load(&RepoDefaults::from_build_location().recorder_config_path)
        .expect("настройки кодера из репозитория");
    let recorder = DesktopVideoRecorder::new(
        refusals,
        encoder_config,
        RecorderDirectories {
            media: data.path().join("video"),
            private: data.path().to_owned(),
        },
    );

    let mut event_loop = EventLoop::builder()
        .with_any_thread(true)
        .build()
        .expect("цикл событий winit");
    let mut host = WindowHost::default();
    let deadline = Instant::now() + STEP_DEADLINE;
    while !host.configured {
        event_loop.pump_app_events(Some(PUMP_SLICE), &mut host);
        assert!(Instant::now() < deadline, "композитор не настроил окно");
    }
    let window = Arc::clone(host.window.as_ref().expect("окно создано"));

    let config = VulkanBackendConfig::from_render_config(&RenderLoopConfig::default(), ValidationMode::FULL)
        .expect("конфиг бэкенда");
    let stream = RawFrameStream::new(RawFrameStreamConfig::default());
    let mut backend = match VulkanDisplayBackend::new_wayland_camera_preview(
        config,
        stream.viewfinder(),
        absent_camera_importer_factory(),
        WhiteLinks::default(),
    ) {
        Ok(backend) => backend,
        Err(error) if gpu_skip_allowed() => {
            println!("ПРОПУСК GPU-проверки: {error} ({SKIP_GPU_ENV}=1)\n{CHILD_DONE_MARK}");
            return;
        }
        Err(error) => panic!("видеокарта не поднялась: {error}"),
    };
    let screen = WaylandSurfaceWindow::new(window).expect("поверхность окна Wayland");
    backend
        .attach(
            NativeSurface::new(SurfaceGeneration::new(1), Box::new(screen)),
            SCREEN_SIZE,
        )
        .expect("экран в окне присоединён");

    let spec = arm_spec();
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Arm(spec)),
        VideoProbeCommandOutcome::Applied
    );
    let mut session = recorder.open(&recorder_spec()).expect("запись открылась");
    let surface = session.take_input_surface().expect("поверхность кодера");
    let accepted = backend.apply_video_probe_command(VideoProbeCommand::AttachEncoder(EncoderAttachRequest {
        surface,
        expected: spec.encoder_format(),
        starts_at: RecordBoundary::from_nanos(0),
        file_orientation: Default::default(),
    }));
    let mut probe = run_video_steps(&mut backend);
    pump_until(
        &mut event_loop,
        &mut host,
        "подключение кодера",
        || {
            probe = run_video_steps(&mut backend);
            probe.active || probe.failed
        },
    );
    assert!(
        probe.active && !probe.failed,
        "кодер не подключился: {accepted:?} {probe:?}"
    );

    let now = SystemTimeSource.monotonic().expect("монотонные часы");
    backend.apply_video_probe_command(VideoProbeCommand::DetachEncoder {
        ends_at: RecordBoundary::from_nanos(now.as_nanos()),
    });
    pump_until(&mut event_loop, &mut host, "отключение кодера", || {
        probe = run_video_steps(&mut backend);
        !probe.active
    });
    assert_eq!(
        probe.phase,
        VideoPathPhase::Armed,
        "после отключения кодера цепочка снова только взведена"
    );

    session.abort();
    let reports = recorder.recording_log().reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].state, RecordingState::Aborted);
    assert!(
        std::fs::read_dir(data.path().join("video/DCIM/Camera"))
            .expect("папка роликов")
            .next()
            .is_none(),
        "от отменённой записи остался файл"
    );
    backend.detach().expect("экран отсоединён");
    println!("{CHILD_DONE_MARK}");
}

#[test]
fn recording_starts_and_stops_while_the_screen_is_a_wayland_window() {
    if std::env::var_os(CHILD_ENV).is_some() {
        record_in_window();
        return;
    }
    if std::env::var(SKIP_WINDOW_ENV).as_deref() == Ok("1") {
        eprintln!("ПРОПУСК: оконные проверки отключены ({SKIP_WINDOW_ENV}=1): нужен вложенный kwin_wayland");
        return;
    }
    let data = ScratchDir::new("recorder-window").expect("временная папка");
    let kwin = NestedKwin::start(&data.path().join("kwin.log"), "recorder")
        .unwrap_or_else(|error| panic!("{error}; пропуск — {SKIP_WINDOW_ENV}=1"));
    let child_log = data.path().join("child.log");
    let log = std::fs::File::create(&child_log).expect("журнал дочернего процесса");
    let status = Command::new(std::env::current_exe().expect("путь проверки"))
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .env("WAYLAND_DISPLAY", &kwin.socket_name)
        .env_remove("DISPLAY")
        .stdout(log.try_clone().expect("журнал дочернего процесса"))
        .stderr(Stdio::from(log))
        .status()
        .expect("дочерний процесс запускается");
    let output = std::fs::read_to_string(&child_log).expect("журнал читается");
    assert!(
        status.success() && output.contains(CHILD_DONE_MARK),
        "{status}: {}",
        tail_of(&child_log)
    );
}
