//! Поток рендера на часах порта: часы теста стоят, пока тест их не сдвинет. Поток обязан при этом жить —
//! рисовать по тикам, звать шаги видео и отвечать на команды, — а «сейчас» и выбор линии кадра брать из порта.

#![allow(clippy::expect_used, reason = "тест: падение и есть сигнал о провале")]

mod support;

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use render_loop::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameTiming, PastPresentation, PresentOutcome,
    TargetChoice,
};
use render_loop::config::RenderLoopConfig;
use render_loop::thread::{FrameClock, FrameTick, FrameWait, RenderLoop, RenderLoopParts};
use render_loop::viewfinder::VideoWorkload;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::surface::{
    NativeSurface, SurfaceGeneration, SurfaceReleaseOutcome, SurfaceSize, surface_release_handoff,
};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::time_source::{SharedTimeSource, TimeSource};
use shell_contract::vsync::{FrameTimelines, VsyncTimeline};
use support::{FakeBackend, FakeCommands, Journal, Probe, SIZE, fake_surface, wait_until};

const DEADLINE: Duration = Duration::from_secs(5);
/// Период линий кадра: 60 Гц.
const PERIOD_NANOS: i64 = 16_666_667;
/// С какого момента шкалы порта начинают часы теста. Настоящие `CLOCK_MONOTONIC` — время с загрузки машины, и
/// линии, отсчитанные от этого числа, были бы по ним безнадёжно в прошлом.
const PORT_START_NANOS: i64 = 1_000_000_000;

/// Часы кадров сцены: тики идут по настоящему темпу, а их линии — от «сейчас» часов порта.
struct PortClock {
    time: Arc<ManualTimeSource>,
}

impl FrameClock for PortClock {
    fn wait_next_frame(&mut self, timeout: Duration) -> FrameWait {
        thread::sleep(timeout.min(Duration::from_millis(2)));
        let now = self.time.monotonic().expect("часы").as_nanos();
        let timelines = FrameTimelines::from_platform_list(3, 2, |index| {
            let periods = i64::try_from(index).expect("индекс") + 1;
            VsyncTimeline {
                vsync_id: periods,
                expected_present: MonotonicNanos::from_nanos(now + periods * PERIOD_NANOS),
                deadline: MonotonicNanos::from_nanos(now + periods * PERIOD_NANOS - 4_000_000),
            }
        })
        .expect("линии корректны");
        let preferred = timelines.preferred();
        FrameWait::Tick(FrameTick {
            sequence: 1,
            expected_present: preferred.expected_present,
            deadline: preferred.deadline,
            skipped_ticks: 0,
            timelines,
        })
    }
}

/// Что получил бэкенд от потока рендера.
#[derive(Default)]
struct Received {
    /// Вызовы в порядке прихода: `time`, `attach`.
    order: Mutex<Vec<&'static str>>,
    time: Mutex<Option<SharedTimeSource>>,
    step_moments: Mutex<Vec<MonotonicNanos>>,
    timings: Mutex<Vec<FrameTiming>>,
}

struct TimedBackend {
    display: FakeBackend,
    received: Arc<Received>,
}

impl DisplayBackend for TimedBackend {
    fn attach_time(&mut self, time: SharedTimeSource) {
        self.received.order.lock().expect("порядок").push("time");
        *self.received.time.lock().expect("часы") = Some(time);
    }

    fn attach(&mut self, surface: NativeSurface, size: SurfaceSize) -> Result<(), AttachError> {
        self.received.order.lock().expect("порядок").push("attach");
        self.display.attach(surface, size)
    }

    fn resize(&mut self, size: SurfaceSize) -> Result<(), BackendError> {
        self.display.resize(size)
    }

    fn render_and_present(&mut self, timing: FrameTiming) -> PresentOutcome {
        self.received.timings.lock().expect("кадры").push(timing);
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

    fn run_video_steps(&mut self, now: MonotonicNanos) {
        self.received.step_moments.lock().expect("шаги").push(now);
    }

    fn video_workload(&self) -> VideoWorkload {
        VideoWorkload::Armed
    }
}

#[test]
fn the_render_thread_lives_on_a_standing_port_clock_and_takes_now_from_it() {
    let time = ManualTimeSource::starting_at(
        MonotonicNanos::from_nanos(PORT_START_NANOS),
        BoottimeNanos::from_nanos(PORT_START_NANOS),
    );
    let journal = Arc::new(Journal::default());
    let received = Arc::new(Received::default());
    let handle = RenderLoop::spawn(RenderLoopParts {
        time: time.clone(),
        config: RenderLoopConfig::default(),
        backend: TimedBackend {
            display: FakeBackend::new(Probe::new(Arc::clone(&journal))),
            received: Arc::clone(&received),
        },
        clock: PortClock {
            time: Arc::clone(&time),
        },
        commands: Arc::new(FakeCommands::default()),
        performance_hints: Arc::new(shell_contract::performance_hint::NoPerformanceHints::new(
            "тест без ADPF",
        )),
    })
    .expect("поток запускается");
    let inbox = handle.inbox();
    inbox.surface_created(fake_surface(&journal, 1));
    inbox.surface_changed(SurfaceGeneration::new(1), SIZE);

    let step_moments = || received.step_moments.lock().expect("шаги").clone();
    assert!(
        wait_until(DEADLINE, || step_moments().len() >= 5
            && handle.status().frames_presented >= 3),
        "кадры и шаги видео идут на стоящих часах: {:?}",
        handle.status()
    );
    assert_eq!(
        received.order.lock().expect("порядок").as_slice(),
        ["time", "attach"],
        "часы выданы до первой surface"
    );
    let start = MonotonicNanos::from_nanos(PORT_START_NANOS);
    assert!(
        step_moments().iter().all(|&moment| moment == start),
        "«сейчас» шагов видео — стоящие часы порта: {:?}",
        step_moments().first()
    );
    // Выбор линии по «сейчас» порта: первая линия ещё выполнима. По настоящим часам все сроки были бы в прошлом.
    let first = received.timings.lock().expect("кадры")[0];
    assert_eq!(first.target.choice, TargetChoice::NearestFeasible);
    assert_eq!(first.target.timeline_index, 1, "{:?}", first.target);
    let backend_time = received.time.lock().expect("часы").clone().expect("часы выданы");
    assert_eq!(backend_time.monotonic().expect("часы"), start);

    time.advance(Duration::from_secs(1));
    let later = MonotonicNanos::from_nanos(PORT_START_NANOS + 1_000_000_000);
    assert!(
        wait_until(DEADLINE, || step_moments().last() == Some(&later)),
        "сдвинутые часы видны шагам"
    );

    // Команда с ответом на стоящих часах: освобождение surface подтверждается.
    let (request, waiter) = surface_release_handoff(SurfaceGeneration::new(1));
    inbox.surface_destroyed(request);
    assert_eq!(waiter.wait(DEADLINE), SurfaceReleaseOutcome::Confirmed);
    drop(handle.stop());
}
