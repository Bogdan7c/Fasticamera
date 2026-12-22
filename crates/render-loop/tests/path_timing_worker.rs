//! Измеритель видеопути на уровне потока рендера (сессия video 11a) через НАСТОЯЩИЙ поток на fake-бэкенде:
//! * искусственно долгий кадр попадает в сводку «`render_frame`» со своим значением, а не размазывается по другим;
//! * команда окна замера обнуляет сводки потока И бэкенда, поднимает номер окна, и старый долгий кадр после неё в
//!   сводках не живёт;
//! * без показа (пауза Activity при взведённом видео) поток меряет сон на ящике и шаги видео отдельными сводками.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use shell_contract::time_source::SystemTimeSource;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use render_loop::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameTiming, PastPresentation, PresentOutcome,
};
use render_loop::config::{RenderLoopConfig, VideoStepsConfig};
use render_loop::path_timing::{BackendPathTiming, TimingCommand, VideoStepCpuTiming};
use render_loop::thread::{RenderLoop, RenderLoopParts, RenderStatus};
use render_loop::viewfinder::VideoWorkload;
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceSize};
use support::{FakeClock, FakeCommands, Journal, SIZE, fake_surface, wait_until};

/// Номер тика, который бэкенд «рисует» заметно дольше остальных.
const LONG_FRAME_TICK: u64 = 6;
/// Длительность искусственно долгого кадра.
const LONG_FRAME: Duration = Duration::from_millis(40);

/// Fake-бэкенд: кадры быстрые, кроме одного долгого; свою часть измерителя держит в атомиках, которые
/// сбрасывает команда окна замера (так видно, что команда дошла до бэкенда).
struct TimedBackend {
    held_surface: Option<NativeSurface>,
    ticks: u64,
    /// Сколько кадров бэкенд «отправил» с последнего сброса окна (отдаётся как `steps_submitted`).
    submitted_since_window: Arc<AtomicU64>,
    /// Сколько раз бэкенд получил команду начала окна.
    window_resets: Arc<AtomicU64>,
    /// Сколько раз поток позвал шаги видео.
    video_step_calls: Arc<AtomicU64>,
    /// Что бэкенд сообщает о видеопути: взведён ли он (нужен потоку без показа).
    workload: VideoWorkload,
    /// Чем отвечает каждый тик показа (кроме долгого кадра, он тоже отвечает этим).
    outcome: PresentOutcome,
}

impl DisplayBackend for TimedBackend {
    fn attach(&mut self, surface: NativeSurface, _size: SurfaceSize) -> Result<(), AttachError> {
        self.held_surface = Some(surface);
        Ok(())
    }

    fn resize(&mut self, _size: SurfaceSize) -> Result<(), BackendError> {
        Ok(())
    }

    fn render_and_present(&mut self, _timing: FrameTiming) -> PresentOutcome {
        let tick = self.ticks;
        self.ticks += 1;
        if tick == LONG_FRAME_TICK {
            std::thread::sleep(LONG_FRAME);
        }
        self.submitted_since_window.fetch_add(1, Ordering::SeqCst);
        self.outcome.clone()
    }

    fn detach(&mut self) -> Option<NativeSurface> {
        self.held_surface.take()
    }

    fn diagnostics(&mut self) -> BackendDiagnostics {
        BackendDiagnostics {
            video_path_timing: BackendPathTiming {
                video_step_cpu: VideoStepCpuTiming {
                    steps_submitted: self.submitted_since_window.load(Ordering::SeqCst),
                    ..VideoStepCpuTiming::default()
                },
                ..BackendPathTiming::default()
            },
            ..BackendDiagnostics::default()
        }
    }

    fn drain_past_presentations(&mut self) -> Vec<PastPresentation> {
        Vec::new()
    }

    fn run_video_steps(&mut self, _now: MonotonicNanos) {
        self.video_step_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn video_workload(&self) -> VideoWorkload {
        self.workload
    }

    fn start_measurement_window(&mut self) {
        self.window_resets.fetch_add(1, Ordering::SeqCst);
        self.submitted_since_window.store(0, Ordering::SeqCst);
    }
}

struct Rig {
    handle: render_loop::thread::RenderLoopHandle,
    window_resets: Arc<AtomicU64>,
    submitted_since_window: Arc<AtomicU64>,
    video_step_calls: Arc<AtomicU64>,
}

fn start(workload: VideoWorkload) -> Rig {
    start_with_outcome(workload, PresentOutcome::Presented)
}

fn start_with_outcome(workload: VideoWorkload, outcome: PresentOutcome) -> Rig {
    let journal = Arc::new(Journal::default());
    let window_resets = Arc::new(AtomicU64::new(0));
    let submitted_since_window = Arc::new(AtomicU64::new(0));
    let video_step_calls = Arc::new(AtomicU64::new(0));
    let (clock, _stop) = FakeClock::new();
    let handle = RenderLoop::spawn(RenderLoopParts {
        time: SystemTimeSource::shared(),
        config: RenderLoopConfig {
            diagnostics_poll_interval_ms: 10,
            video_steps: VideoStepsConfig {
                step_interval_without_display_ms: 4,
                ..VideoStepsConfig::default()
            },
            ..RenderLoopConfig::default()
        },
        backend: TimedBackend {
            held_surface: None,
            ticks: 0,
            submitted_since_window: Arc::clone(&submitted_since_window),
            window_resets: Arc::clone(&window_resets),
            video_step_calls: Arc::clone(&video_step_calls),
            workload,
            outcome,
        },
        clock,
        commands: Arc::new(FakeCommands::default()),
        performance_hints: Arc::new(shell_contract::performance_hint::fake::FakePerformanceHints::new(1)),
    })
    .expect("поток запускается");
    let inbox = handle.inbox();
    inbox.surface_created(fake_surface(&journal, 1));
    inbox.surface_changed(SurfaceGeneration::new(1), SIZE);
    Rig {
        handle,
        window_resets,
        submitted_since_window,
        video_step_calls,
    }
}

fn wait_for_status(rig: &Rig, what: &str, condition: impl Fn(&RenderStatus) -> bool) -> RenderStatus {
    let mut last = rig.handle.status();
    assert!(
        wait_until(Duration::from_secs(20), || {
            last = rig.handle.status();
            condition(&last)
        }),
        "не дождались: {what}; последний статус: {:?}",
        last.video_path_timing
    );
    last
}

#[test]
fn an_artificially_long_frame_lands_in_the_render_frame_summary_with_its_own_value() {
    let rig = start(VideoWorkload::Idle);
    // Сводка итерации отстаёт на одну итерацию (снимок строится внутри неё, до её конца): ждём обе сводки.
    let status = wait_for_status(
        &rig,
        "долгий кадр в сводках кадра и итерации",
        |status| {
            let loop_cpu = &status.video_path_timing.loop_cpu;
            loop_cpu.render_frame.max >= LONG_FRAME && loop_cpu.iteration.max >= LONG_FRAME
        },
    );
    let loop_cpu = status.video_path_timing.loop_cpu;
    // Значение долгого кадра — в «render_frame», в пределах разумного (сон 40 мс + накладные расходы).
    assert!(
        loop_cpu.render_frame.max < LONG_FRAME * 5,
        "максимум кадра не должен быть выдуман: {:?}",
        loop_cpu.render_frame
    );
    assert!(loop_cpu.render_frame.samples >= LONG_FRAME_TICK, "кадры считаются");
    // Один долгий кадр среди быстрых: медиана остаётся быстрой (иначе сводка размазала бы выброс).
    assert!(
        loop_cpu.render_frame.p50 < LONG_FRAME / 2,
        "медиана быстрых кадров: {:?}",
        loop_cpu.render_frame
    );
    // Долгий кадр — часть итерации, но не наоборот: максимум итерации не меньше максимума кадра.
    assert!(loop_cpu.iteration.max >= loop_cpu.render_frame.max, "{loop_cpu:?}");
    assert!(loop_cpu.vsync_wait.samples > 0, "ожидание vsync измеряется");
    assert!(loop_cpu.publish.samples > 0, "публикация статуса измеряется");
    assert!(status.video_path_timing.window.iterations > 0);
    let _ = rig.handle.stop();
}

#[test]
fn start_window_command_resets_thread_and_backend_summaries_and_bumps_the_window_number() {
    let rig = start(VideoWorkload::Idle);
    let before = wait_for_status(
        &rig,
        "долгий кадр в сводке и шаги бэкенда",
        |status| {
            status.video_path_timing.loop_cpu.render_frame.max >= LONG_FRAME
                && status.video_path_timing.video_step_cpu.steps_submitted >= 8
        },
    );
    assert_eq!(
        before.video_path_timing.window.number, 0,
        "окно с запуска потока — нулевое"
    );
    let steps_before_reset = before.video_path_timing.video_step_cpu.steps_submitted;

    let delivery = rig.handle.inbox().timing_command(TimingCommand::StartWindow);
    assert_eq!(delivery, render_loop::mailbox::InboxDelivery::Delivered);
    let after = wait_for_status(&rig, "новое окно с номером 1", |status| {
        status.video_path_timing.window.number == 1
    });

    // Команда дошла и до бэкенда (его сводки обнулены), и до потока (его сводки обнулены): старого долгого кадра нет.
    assert_eq!(rig.window_resets.load(Ordering::SeqCst), 1);
    assert!(
        after.video_path_timing.video_step_cpu.steps_submitted < steps_before_reset,
        "сводка бэкенда после сброса начинается заново: было {steps_before_reset}, стало {}",
        after.video_path_timing.video_step_cpu.steps_submitted
    );
    // Дальше потоку нужны свежие выборки; старого 40-мс выброса в них быть не может (долгий кадр был один, до сброса).
    let later = wait_for_status(&rig, "свежие кадры нового окна", |status| {
        status.video_path_timing.loop_cpu.render_frame.samples >= 5
    });
    assert!(
        later.video_path_timing.loop_cpu.render_frame.max < LONG_FRAME,
        "старый долгий кадр пережил сброс окна: {:?}",
        later.video_path_timing.loop_cpu.render_frame
    );
    assert_eq!(
        later.video_path_timing.window.number, 1,
        "номер растёт только по команде"
    );

    // Вторая команда — второе окно: счётчик не залипает.
    rig.handle.inbox().timing_command(TimingCommand::StartWindow);
    wait_for_status(&rig, "окно номер 2", |status| {
        status.video_path_timing.window.number == 2
    });
    assert_eq!(rig.window_resets.load(Ordering::SeqCst), 2);
    assert!(rig.submitted_since_window.load(Ordering::SeqCst) < 10_000);
    let _ = rig.handle.stop();
}

#[test]
fn without_presentation_the_thread_measures_its_mailbox_sleep_and_video_steps_separately() {
    let rig = start(VideoWorkload::Armed);
    // Пауза Activity: surface жива, показа нет, а взведённое видео обязано продолжать шаги по таймеру.
    wait_for_status(&rig, "первые кадры показа", |status| {
        status.frames_presented >= 3
    });
    rig.handle.inbox().paused();
    let steps_at_pause = rig.video_step_calls.load(Ordering::SeqCst);
    // Окно начинается уже на паузе: в нём не должно быть ни одного кадра показа.
    rig.handle.inbox().timing_command(TimingCommand::StartWindow);
    let status = wait_for_status(
        &rig,
        "сон на ящике и шаги без показа",
        |status| {
            let loop_cpu = &status.video_path_timing.loop_cpu;
            status.video_path_timing.window.number == 1
                && loop_cpu.idle_wait_without_display.samples >= 4
                && loop_cpu.video_steps_without_display.samples >= 4
        },
    );
    let loop_cpu = status.video_path_timing.loop_cpu;
    assert!(
        rig.video_step_calls.load(Ordering::SeqCst) >= steps_at_pause + 4,
        "бэкенд получил шаги видео без показа"
    );
    assert_eq!(
        loop_cpu.render_frame.samples, 0,
        "без показа кадров экрана нет, их сводка пуста: {loop_cpu:?}"
    );
    assert_eq!(loop_cpu.vsync_wait.samples, 0, "без показа vsync не ждётся");
    let _ = rig.handle.stop();
}

#[test]
fn a_display_suppressed_tick_is_not_counted_as_an_unchanged_skip_nor_as_a_presented_frame() {
    let rig = start_with_outcome(VideoWorkload::Armed, PresentOutcome::DisplaySuppressed);
    let status = wait_for_status(
        &rig,
        "десяток тиков с подавленным показом",
        |status| status.video_path_timing.loop_cpu.render_frame.samples >= 10,
    );
    assert_eq!(status.frames_presented, 0, "подавленный тик на экран не показан");
    assert_eq!(
        status.ticks_skipped_unchanged, 0,
        "подавление замером — не «ничего не изменилось»: счётчик пропусков не растёт"
    );
    let _ = rig.handle.stop();
}
