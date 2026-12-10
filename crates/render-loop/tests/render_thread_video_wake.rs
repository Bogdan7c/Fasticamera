//! Поток рендера будится событиями видеопути, а не только тиком экрана (сессия video 11a, пакет P3).
//!
//! Настоящий поток `fasticamera-render` целиком, часы кадров без единого тика («экран молчит»), поддельный бэкенд с
//! учётом вызовов шагов видео. Проверяется то, что раньше было невозможно:
//! * без тиков экрана взведённое видео всё равно получает шаги (молчащий или залипший экран не стоит файлу кадров);
//! * приход кадра камеры будит поток сразу (задержка в единицы миллисекунд при сроке опроса 33 мс), в фото-режиме
//!   приход кадра поток не будит;
//! * пока GPU работает над шагом (бэкенд отвечает «в полёте»), поток опрашивает завершение раз в миллисекунду, и кадр
//!   уходит кодеру сразу после готовности, а не на ближайшем тике или кадре камеры.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use raw_frame_stream::FrameArrivalListener;
use render_loop::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameTiming, PastPresentation, PresentOutcome,
};
use render_loop::config::{RenderLoopConfig, VideoStepsConfig};
use render_loop::mailbox::InboxDelivery;
use render_loop::thread::{
    FrameClock, FrameWait, RenderLoop, RenderLoopHandle, RenderLoopParts, RenderWake, WakeTarget,
};
use render_loop::viewfinder::{VideoGpuWatch, VideoWorkload};
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceSize};
use support::{FakeBackend, FakeCommands, Journal, Probe, fake_surface, wait_until};

const DEADLINE: Duration = Duration::from_secs(5);
const SIZE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};

/// Общее состояние часов-«молчунов»: тиков не бывает никогда, будить их можно.
#[derive(Default)]
struct QuietClockState {
    kicked: Mutex<bool>,
    wakeup: Condvar,
    stopped: AtomicBool,
}

struct QuietKick(Arc<QuietClockState>);

impl WakeTarget for QuietKick {
    fn wake(&self) {
        *self.0.kicked.lock().expect("замок") = true;
        self.0.wakeup.notify_all();
    }
}

/// Часы кадров без тиков: экран «молчит» (залип, медленный показ, нет vsync). Просыпаются по сроку или по пробуждению.
struct QuietClock {
    state: Arc<QuietClockState>,
}

impl QuietClock {
    fn sleep(&self, timeout: Duration, wakeable: bool) -> FrameWait {
        let mut kicked = self.state.kicked.lock().expect("замок");
        let deadline = Instant::now() + timeout;
        loop {
            if self.state.stopped.load(Ordering::SeqCst) {
                return FrameWait::Stopped;
            }
            if wakeable && *kicked {
                *kicked = false;
                return FrameWait::Woken;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return FrameWait::TimedOut;
            }
            // Остановка и пробуждение приходят из других потоков: просыпаемся хотя бы раз в 5 мс проверить остановку.
            let slice = remaining.min(Duration::from_millis(5));
            kicked = self.state.wakeup.wait_timeout(kicked, slice).expect("замок").0;
        }
    }
}

impl FrameClock for QuietClock {
    fn wait_next_frame(&mut self, timeout: Duration) -> FrameWait {
        self.sleep(timeout, false)
    }

    fn wait_next_frame_or_wake(&mut self, timeout: Duration) -> FrameWait {
        self.sleep(timeout, true)
    }

    fn wake_target(&self) -> Option<Arc<dyn WakeTarget>> {
        Some(Arc::new(QuietKick(Arc::clone(&self.state))))
    }
}

/// Что видит тест: состояние видеопути и вызовы шагов с их моментами.
#[derive(Default)]
struct VideoProbe {
    armed: AtomicBool,
    gpu_in_flight: AtomicBool,
    step_calls: AtomicU64,
    step_moments: Mutex<Vec<Instant>>,
    wake: Mutex<Option<RenderWake>>,
}

struct WakeAwareBackend {
    display: FakeBackend,
    video: Arc<VideoProbe>,
}

impl DisplayBackend for WakeAwareBackend {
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
        self.video.step_moments.lock().expect("замок").push(Instant::now());
        self.video.step_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn video_workload(&self) -> VideoWorkload {
        if self.video.armed.load(Ordering::SeqCst) {
            VideoWorkload::Armed
        } else {
            VideoWorkload::Idle
        }
    }

    fn video_gpu_watch(&self) -> VideoGpuWatch {
        if self.video.gpu_in_flight.load(Ordering::SeqCst) {
            VideoGpuWatch::WorkInFlight
        } else {
            VideoGpuWatch::NothingInFlight
        }
    }

    fn attach_render_wake(&mut self, wake: RenderWake) {
        *self.video.wake.lock().expect("замок") = Some(wake);
    }
}

struct Rig {
    handle: RenderLoopHandle,
    journal: Arc<Journal>,
    video: Arc<VideoProbe>,
    clock: Arc<QuietClockState>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.clock.stopped.store(true, Ordering::SeqCst);
    }
}

fn start(video_steps: VideoStepsConfig) -> Rig {
    let journal = Arc::new(Journal::default());
    let probe = Probe::new(Arc::clone(&journal));
    let video = Arc::new(VideoProbe::default());
    let clock_state = Arc::new(QuietClockState::default());
    let handle = RenderLoop::spawn(RenderLoopParts {
        config: RenderLoopConfig {
            video_steps,
            ..RenderLoopConfig::default()
        },
        backend: WakeAwareBackend {
            display: FakeBackend::new(probe),
            video: Arc::clone(&video),
        },
        clock: QuietClock {
            state: Arc::clone(&clock_state),
        },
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
        clock: clock_state,
    }
}

impl Rig {
    /// Показывает surface: поток входит в режим показа и ждёт тик, которого не будет.
    fn show_surface(&self) {
        let inbox = self.handle.inbox();
        assert_eq!(
            inbox.surface_created(fake_surface(&self.journal, 1)),
            InboxDelivery::Delivered
        );
        inbox.surface_changed(SurfaceGeneration::new(1), SIZE);
        // Пульт пробуждения регистрируется потоком до цикла; ждём, пока бэкенд его получит.
        assert!(
            wait_until(DEADLINE, || self.video.wake.lock().expect("замок").is_some()),
            "бэкенд не получил пульт пробуждения"
        );
    }

    fn step_calls(&self) -> u64 {
        self.video.step_calls.load(Ordering::SeqCst)
    }

    /// Сообщает, что пришёл кадр камеры (как слушатель хаба кадров).
    fn camera_frame_arrives(&self) {
        let wake = self.video.wake.lock().expect("замок").clone().expect("пульт получен");
        wake.frame_arrived();
    }
}

fn config(step_interval_without_display_ms: u32) -> VideoStepsConfig {
    VideoStepsConfig {
        step_interval_without_display_ms,
        ..VideoStepsConfig::default()
    }
}

#[test]
fn with_no_vsync_at_all_the_armed_video_path_still_steps_and_no_screen_frame_is_shown() {
    let rig = start(config(4));
    rig.show_surface();
    rig.video.armed.store(true, Ordering::SeqCst);

    assert!(
        wait_until(DEADLINE, || rig.step_calls() >= 10),
        "без тиков экрана шаги видео не идут: {} вызовов",
        rig.step_calls()
    );
    assert_eq!(
        rig.handle.status().frames_presented,
        0,
        "тиков не было: экран не показывал ничего, а видео шло само по себе"
    );
}

#[test]
fn a_camera_frame_arrival_wakes_the_armed_thread_at_once_instead_of_waiting_for_the_poll_timer() {
    // Срок опроса 33 мс (максимум): только событие приводит шаг видео к кадру за единицы миллисекунд.
    let rig = start(config(33));
    rig.show_surface();
    rig.video.armed.store(true, Ordering::SeqCst);
    // Дать потоку заметить взвод и уснуть на длинном сроке.
    std::thread::sleep(Duration::from_millis(150));

    let mut latencies = Vec::new();
    // Неровные паузы (простые числа): ровный шаг мог бы совпасть по фазе с собственным циклом потока, и опрос по
    // таймеру выглядел бы как событие. С неровными паузами таймер даёт разброс 0..33 мс, событие — доли миллисекунды.
    for pause_ms in [47, 31, 59, 37, 71, 41, 53, 43, 67, 29] {
        std::thread::sleep(Duration::from_millis(pause_ms));
        let before = Instant::now();
        rig.camera_frame_arrives();
        let reacted = wait_until(Duration::from_millis(200), || {
            rig.video
                .step_moments
                .lock()
                .expect("замок")
                .iter()
                .any(|moment| *moment >= before)
        });
        assert!(reacted, "шаг видео не вызван после прихода кадра");
        let first_call_after = rig
            .video
            .step_moments
            .lock()
            .expect("замок")
            .iter()
            .copied()
            .find(|moment| *moment >= before)
            .expect("вызов есть");
        latencies.push(first_call_after.duration_since(before));
    }
    // Таймер срока 33 мс дал бы разброс задержки 0..33 мс: все десять ниже 12 мс — только от события.
    let worst = latencies.iter().max().copied().expect("замеры");
    assert!(
        worst < Duration::from_millis(12),
        "задержка шага после прихода кадра должна быть событийной, а была {latencies:?}"
    );
}

#[test]
fn camera_frame_arrivals_do_not_wake_the_thread_in_photo_mode() {
    let rig = start(config(33));
    rig.show_surface();
    // Видеопуть не взведён (фото-режим): шагов нет и пробуждать поток каждым кадром камеры незачем.
    let before = rig.step_calls();
    for _ in 0..20 {
        rig.camera_frame_arrives();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        rig.step_calls(),
        before,
        "в фото-режиме приходы кадров не запускают шаги видео"
    );
    assert_eq!(rig.step_calls(), 0);
}

#[test]
fn while_gpu_work_is_in_flight_the_thread_polls_completion_every_millisecond_with_no_tick_and_no_frame() {
    // Срок без работы GPU — 20 мс; пока бэкенд отвечает «в полёте» — 1 мс (`gpu_poll_interval_us`).
    let rig = start(VideoStepsConfig {
        step_interval_without_display_ms: 20,
        gpu_poll_interval_us: 1_000,
        ..VideoStepsConfig::default()
    });
    rig.show_surface();
    rig.video.armed.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(100));

    let idle_before = rig.step_calls();
    std::thread::sleep(Duration::from_millis(300));
    let idle_calls = rig.step_calls() - idle_before;

    rig.video.gpu_in_flight.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(60));
    let busy_before = rig.step_calls();
    std::thread::sleep(Duration::from_millis(300));
    let busy_calls = rig.step_calls() - busy_before;

    assert!(
        idle_calls <= 20,
        "без работы GPU опрос идёт по длинному сроку (20 мс), было {idle_calls} вызовов за 300 мс"
    );
    assert!(
        busy_calls >= 80,
        "пока GPU работает, завершение проверяется раз в миллисекунду (кадр уходит кодеру сразу после готовности), \
         было {busy_calls} вызовов за 300 мс"
    );
}
