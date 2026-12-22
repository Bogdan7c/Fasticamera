//! Поток рендера двигает шаги видео без показа (FixB2 #16).
//!
//! Настоящий поток `fasticamera-render` целиком: Activity на паузе (surface жива, показа нет), а видеопуть
//! взведён. Раньше шаги шли только вместе с показом, и во время записи очередь `EveryFrame` переполнялась,
//! а файл терял кадры. Теперь пока бэкенд отвечает `Armed`, поток просыпается по таймеру конфига и зовёт
//! `run_video_steps`; без взвода поток спит на ящике без пробуждений, а возобновление показа не ломается.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use shell_contract::time_source::SystemTimeSource;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use render_loop::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameTiming, PastPresentation, PresentOutcome,
};
use render_loop::config::{RenderLoopConfig, VideoStepsConfig};
use render_loop::mailbox::InboxDelivery;
use render_loop::thread::{RenderLoop, RenderLoopHandle, RenderLoopParts};
use render_loop::viewfinder::VideoWorkload;
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceSize};
use support::{FakeBackend, FakeClock, FakeCommands, Journal, Probe, fake_surface, wait_until};

const DEADLINE: Duration = Duration::from_secs(5);
const SIZE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};

/// Что видит тест: взведён ли «видеопуть» и сколько раз поток позвал шаги видео.
#[derive(Default)]
struct VideoProbe {
    armed: AtomicBool,
    step_calls: AtomicU64,
}

/// Показ — общий fake, видео — поддельное с учётом вызовов шагов.
struct VideoCapableBackend {
    display: FakeBackend,
    video: Arc<VideoProbe>,
}

impl DisplayBackend for VideoCapableBackend {
    fn attach(&mut self, surface: NativeSurface, size: SurfaceSize) -> Result<(), AttachError> {
        self.display.attach(surface, size)
    }

    fn resize(&mut self, size: SurfaceSize) -> Result<(), BackendError> {
        self.display.resize(size)
    }

    fn render_and_present(&mut self, timing: FrameTiming) -> PresentOutcome {
        self.display.render_and_present(timing)
    }

    fn detach(&mut self) -> Option<NativeSurface> {
        self.display.detach()
    }

    fn diagnostics(&mut self) -> BackendDiagnostics {
        self.display.diagnostics()
    }

    fn drain_past_presentations(&mut self) -> Vec<PastPresentation> {
        self.display.drain_past_presentations()
    }

    fn run_video_steps(&mut self, _now: MonotonicNanos) {
        self.video.step_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn video_workload(&self) -> VideoWorkload {
        if self.video.armed.load(Ordering::SeqCst) {
            VideoWorkload::Armed
        } else {
            VideoWorkload::Idle
        }
    }
}

struct Rig {
    handle: RenderLoopHandle,
    journal: Arc<Journal>,
    video: Arc<VideoProbe>,
    clock_stop: Arc<AtomicBool>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.clock_stop.store(true, Ordering::SeqCst);
    }
}

fn start() -> Rig {
    let journal = Arc::new(Journal::default());
    let probe = Probe::new(Arc::clone(&journal));
    let video = Arc::new(VideoProbe::default());
    let (clock, clock_stop) = FakeClock::new();
    let handle = RenderLoop::spawn(RenderLoopParts {
        time: SystemTimeSource::shared(),
        config: RenderLoopConfig {
            video_steps: VideoStepsConfig {
                step_interval_without_display_ms: 2,
                ..VideoStepsConfig::default()
            },
            ..RenderLoopConfig::default()
        },
        backend: VideoCapableBackend {
            display: FakeBackend::new(probe),
            video: Arc::clone(&video),
        },
        clock,
        commands: Arc::new(FakeCommands::default()),
        performance_hints: Arc::new(shell_contract::performance_hint::NoPerformanceHints::new(
            "тест без ADPF",
        )),
    })
    .expect("поток запускается");
    Rig {
        handle,
        journal,
        video,
        clock_stop,
    }
}

impl Rig {
    fn show_surface_and_wait_for_frames(&self) {
        let inbox = self.handle.inbox();
        assert_eq!(
            inbox.surface_created(fake_surface(&self.journal, 1)),
            InboxDelivery::Delivered
        );
        inbox.surface_changed(SurfaceGeneration::new(1), SIZE);
        assert!(
            wait_until(DEADLINE, || self.handle.status().frames_presented >= 3),
            "кадры не пошли: {:?}",
            self.handle.status()
        );
    }

    fn pause_and_wait_until_presentation_stops(&self) -> u64 {
        assert_eq!(self.handle.inbox().paused(), InboxDelivery::Delivered);
        // Показ остановился: счётчик кадров перестал расти.
        let mut last = self.handle.status().frames_presented;
        assert!(
            wait_until(DEADLINE, || {
                std::thread::sleep(Duration::from_millis(30));
                let now = self.handle.status().frames_presented;
                let stable = now == last;
                last = now;
                stable
            }),
            "показ не остановился на паузе"
        );
        last
    }
}

#[test]
fn an_armed_video_path_keeps_stepping_while_the_activity_is_paused_and_nothing_is_presented() {
    let rig = start();
    rig.show_surface_and_wait_for_frames();
    rig.video.armed.store(true, Ordering::SeqCst);
    let frames_when_paused = rig.pause_and_wait_until_presentation_stops();

    let calls_when_paused = rig.video.step_calls.load(Ordering::SeqCst);
    assert!(
        wait_until(DEADLINE, || {
            rig.video.step_calls.load(Ordering::SeqCst) >= calls_when_paused + 5
        }),
        "шаги видео без показа не идут: {} вызовов",
        rig.video.step_calls.load(Ordering::SeqCst)
    );
    assert_eq!(
        rig.handle.status().frames_presented,
        frames_when_paused,
        "показа при этом нет: шаги идут сами по себе"
    );
}

#[test]
fn without_an_armed_video_path_the_paused_thread_sleeps_and_never_steps_video() {
    let rig = start();
    rig.show_surface_and_wait_for_frames();
    let _ = rig.pause_and_wait_until_presentation_stops();
    let calls_when_paused = rig.video.step_calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        rig.video.step_calls.load(Ordering::SeqCst),
        calls_when_paused,
        "видеопуть не взведён: поток спит на ящике без пробуждений ради видео"
    );
}
