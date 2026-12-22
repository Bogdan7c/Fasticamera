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

use shell_contract::time_source::SystemTimeSource;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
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

const GPU_EVENT_DRIVEN: u8 = 1;
const GPU_POLLED: u8 = 2;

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
    /// Что бэкенд отвечает про работу GPU: `GPU_*`.
    gpu_watch: AtomicU8,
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
        match self.video.gpu_watch.load(Ordering::SeqCst) {
            GPU_EVENT_DRIVEN => VideoGpuWatch::WorkInFlightEventDriven,
            GPU_POLLED => VideoGpuWatch::WorkInFlightPolled,
            _ => VideoGpuWatch::NothingInFlight,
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
        time: SystemTimeSource::shared(),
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

    /// Сообщает, что GPU закончил работу видеопути (как поток-ожидатель).
    fn gpu_completes(&self) {
        let wake = self.video.wake.lock().expect("замок").clone().expect("пульт получен");
        wake.gpu_completed();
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
fn while_gpu_work_is_in_flight_without_events_the_thread_polls_completion_every_millisecond() {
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

    rig.video.gpu_watch.store(GPU_POLLED, Ordering::SeqCst);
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

#[test]
fn while_gpu_work_is_in_flight_with_events_the_thread_does_not_poll_by_timer() {
    // Работа в полёте, но завершение придёт событием (поток-ожидатель): таймер 1 мс не нужен, спим на длинном сроке.
    let rig = start(VideoStepsConfig {
        step_interval_without_display_ms: 20,
        gpu_poll_interval_us: 1_000,
        ..VideoStepsConfig::default()
    });
    rig.show_surface();
    rig.video.armed.store(true, Ordering::SeqCst);
    rig.video.gpu_watch.store(GPU_EVENT_DRIVEN, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(100));
    let before = rig.step_calls();
    std::thread::sleep(Duration::from_millis(300));
    let calls = rig.step_calls() - before;
    assert!(
        calls <= 20,
        "с событиями поток спит по служебному сроку (20 мс), а не опрашивает раз в миллисекунду: {calls} вызовов за 300 мс"
    );
}

#[test]
fn a_gpu_completion_event_wakes_the_thread_at_once_and_is_counted_apart_from_frames_and_timers() {
    let rig = start(config(33));
    rig.show_surface();
    rig.video.armed.store(true, Ordering::SeqCst);
    rig.video.gpu_watch.store(GPU_EVENT_DRIVEN, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(150));

    let mut latencies = Vec::new();
    for pause_ms in [47, 31, 59, 37, 71, 41, 53, 43, 67, 29] {
        std::thread::sleep(Duration::from_millis(pause_ms));
        let before = Instant::now();
        rig.gpu_completes();
        assert!(
            wait_until(Duration::from_millis(200), || {
                rig.video
                    .step_moments
                    .lock()
                    .expect("замок")
                    .iter()
                    .any(|moment| *moment >= before)
            }),
            "шаг видео не вызван после события GPU"
        );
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
    let worst = latencies.iter().max().copied().expect("замеры");
    assert!(
        worst < Duration::from_millis(12),
        "задержка шага после события GPU должна быть событийной, а была {latencies:?}"
    );
    // Измеритель делит пробуждения: события GPU отдельно от прихода кадров (кадров не было) и от таймера.
    assert!(
        wait_until(DEADLINE, || rig
            .handle
            .status()
            .video_path_timing
            .loop_cpu
            .wake_reasons
            .gpu_completions
            >= 8),
        "события GPU не посчитаны отдельно: {:?}",
        rig.handle.status().video_path_timing.loop_cpu.wake_reasons
    );
    assert_eq!(
        rig.handle
            .status()
            .video_path_timing
            .loop_cpu
            .wake_reasons
            .frame_arrivals,
        0,
        "кадры камеры не приходили: причина «пришёл кадр» не должна расти"
    );
}

#[test]
fn awake_counts_stay_within_the_events_that_arrived_plus_the_service_timer() {
    let rig = start(config(33));
    rig.show_surface();
    rig.video.armed.store(true, Ordering::SeqCst);
    rig.video.gpu_watch.store(GPU_EVENT_DRIVEN, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(100));
    let baseline = rig.handle.status().video_path_timing.loop_cpu.wake_reasons;

    // 30 кадров камеры по 16 мс и 30 завершений GPU через 5 мс после каждого: 60 событий за ~0,5 с.
    let started = Instant::now();
    for _ in 0..30 {
        rig.camera_frame_arrives();
        std::thread::sleep(Duration::from_millis(5));
        rig.gpu_completes();
        std::thread::sleep(Duration::from_millis(11));
    }
    let elapsed = started.elapsed();
    std::thread::sleep(Duration::from_millis(60));
    let after = rig.handle.status().video_path_timing.loop_cpu.wake_reasons;

    let frame_wakes = after.frame_arrivals - baseline.frame_arrivals;
    let gpu_wakes = after.gpu_completions - baseline.gpu_completions;
    let timer_wakes = after.timers - baseline.timers;
    assert!(
        frame_wakes <= 30,
        "пробуждений по кадрам {frame_wakes} больше самих кадров (30)"
    );
    assert!(
        gpu_wakes <= 30,
        "пробуждений по событиям GPU {gpu_wakes} больше самих событий (30)"
    );
    assert!(
        frame_wakes + gpu_wakes >= 30,
        "события обязаны будить: {frame_wakes}+{gpu_wakes}"
    );
    // Служебный таймер (33 мс) — не опрос по 1 мс: за интервал не больше срока/33 мс плюс допуск.
    let allowed_timers = u64::try_from((elapsed + Duration::from_millis(160)).as_millis() / 33).expect("число") + 3;
    assert!(
        timer_wakes <= allowed_timers,
        "таймерных пробуждений {timer_wakes} за {elapsed:?}: поток не должен опрашивать чаще служебного срока ({allowed_timers})"
    );
}
