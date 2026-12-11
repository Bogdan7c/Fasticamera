//! Подсказка системе (ADPF) о работе шага видео через НАСТОЯЩИЙ поток рендера на fake-бэкенде (пакет P7 сессии
//! video 11a, переключатель замера `render.video_path_ab.performance_hint`).
//!
//! Бэкенд отвечает «видеопуть взведён» и выдаёт работы шагов (как после сбора слота шага); проверяется весь путь
//! от выдачи до платформы: поток сам вычерпывает работы, сессию создаёт он же на своём потоке, отчёт уходит по
//! каждому шагу с верными числами, снятие взвода закрывает сессию, а состояние видно в статусе (откуда его берёт
//! отчёт `video-budget`). Выключенный переключатель не делает ни одного вызова к платформе.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use render_loop::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameTiming, PastPresentation, PresentOutcome,
    VideoStepWork,
};
use render_loop::config::{RenderLoopConfig, VideoPathAbConfig, VideoPerformanceHint, VideoStepTargetFraction};
use render_loop::mailbox::InboxDelivery;
use render_loop::thread::{
    AdpfSessionState, RENDER_THREAD_NAME, RenderLoop, RenderLoopHandle, RenderLoopParts, RenderStatus,
};
use render_loop::viewfinder::VideoWorkload;
use shell_contract::clock::MonotonicNanos;
use shell_contract::performance_hint::fake::{FakeHintBehavior, FakePerformanceHints};
use shell_contract::performance_hint::{HintThreadId, PerformanceHintError};
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceSize};
use support::{FakeBackend, FakeClock, FakeCommands, Journal, Probe, SIZE, fake_surface, wait_until};

const DEADLINE: Duration = Duration::from_secs(5);
const FAKE_TID: i32 = 555;
const PERIOD_60: Duration = Duration::from_nanos(16_666_667);
const PERIOD_30: Duration = Duration::from_nanos(33_333_333);
const FRACTION: f64 = 0.63;

/// Что тест подкладывает бэкенду: взведён ли путь и какие работы шагов он выдаст потоку.
#[derive(Default)]
struct VideoStepSource {
    armed: AtomicBool,
    pending_works: Mutex<VecDeque<VideoStepWork>>,
}

impl VideoStepSource {
    fn push_steps(&self, count: u64, period: Duration, gpu: Duration) {
        let mut pending = self.pending_works.lock().expect("работы");
        for index in 0..count {
            pending.push_back(VideoStepWork {
                started_at: MonotonicNanos::from_nanos(1_000_000_000 + i64::try_from(index).expect("индекс") * 1_000),
                cpu: Duration::from_millis(2),
                gpu,
                camera_frame_period: period,
            });
        }
    }

    fn undrained(&self) -> usize {
        self.pending_works.lock().expect("работы").len()
    }
}

/// Показ — общий fake, шаги видео — поддельные.
struct SteppingBackend {
    display: FakeBackend,
    source: Arc<VideoStepSource>,
}

impl DisplayBackend for SteppingBackend {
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

    fn video_workload(&self) -> VideoWorkload {
        if self.source.armed.load(Ordering::SeqCst) {
            VideoWorkload::Armed
        } else {
            VideoWorkload::Idle
        }
    }

    fn drain_video_step_works(&mut self) -> Vec<VideoStepWork> {
        self.source.pending_works.lock().expect("работы").drain(..).collect()
    }
}

struct Rig {
    handle: RenderLoopHandle,
    source: Arc<VideoStepSource>,
    clock_stop: Arc<AtomicBool>,
}

fn start(hint: VideoPerformanceHint, fake: &FakePerformanceHints) -> Rig {
    let journal = Arc::new(Journal::default());
    let probe = Probe::new(Arc::clone(&journal));
    let source = Arc::new(VideoStepSource::default());
    let (clock, clock_stop) = FakeClock::new();
    let handle = RenderLoop::spawn(RenderLoopParts {
        config: RenderLoopConfig {
            diagnostics_poll_interval_ms: 5,
            video_path_ab: VideoPathAbConfig {
                performance_hint: hint,
                ..VideoPathAbConfig::default()
            },
            ..RenderLoopConfig::default()
        },
        backend: SteppingBackend {
            display: FakeBackend::new(probe),
            source: Arc::clone(&source),
        },
        clock,
        commands: Arc::new(FakeCommands::default()),
        performance_hints: Arc::new(fake.clone()),
    })
    .expect("поток запускается");
    let inbox = handle.inbox();
    assert_eq!(
        inbox.surface_created(fake_surface(&journal, 1)),
        InboxDelivery::Delivered
    );
    inbox.surface_changed(SurfaceGeneration::new(1), SIZE);
    Rig {
        handle,
        source,
        clock_stop,
    }
}

impl Rig {
    /// Останавливает поток рендера и часы (поток закрывает свои сессии при выходе).
    fn stop(self) {
        self.clock_stop.store(true, Ordering::SeqCst);
        drop(self.handle.stop());
    }

    fn wait_status(&self, what: &str, condition: impl Fn(&RenderStatus) -> bool) -> RenderStatus {
        assert!(
            wait_until(DEADLINE, || condition(&self.handle.status())),
            "{what}: {:?}",
            self.handle.status().video_path_timing.performance_hint
        );
        self.handle.status()
    }
}

fn enabled() -> VideoPerformanceHint {
    VideoPerformanceHint::VideoStep {
        target_fraction: VideoStepTargetFraction::new(FRACTION).expect("доля в диапазоне"),
    }
}

#[test]
fn every_step_of_an_armed_video_path_is_reported_by_the_render_thread_and_disarming_closes_the_session() {
    let fake = FakePerformanceHints::new(FAKE_TID);
    let rig = start(enabled(), &fake);
    rig.source.armed.store(true, Ordering::SeqCst);
    rig.source.push_steps(12, PERIOD_60, Duration::from_millis(12));

    let status = rig.wait_status(
        "отчёты по шагам не дошли до платформы",
        |status| status.video_path_timing.performance_hint.reports_sent >= 12,
    );
    let hint = status.video_path_timing.performance_hint;
    assert_eq!(hint.session, AdpfSessionState::Active);
    assert_eq!(hint.mode, enabled(), "значение переключателя видно в статусе");
    assert_eq!(hint.target, Some(PERIOD_60.mul_f64(FRACTION)));
    assert_eq!(hint.last_actual, Some(Duration::from_millis(14)), "GPU 12 + CPU 2");

    let journal = fake.journal();
    assert_eq!(journal.sessions_created, vec![vec![HintThreadId::from_raw(FAKE_TID)]]);
    assert_eq!(
        journal.creating_threads,
        vec![Some(RENDER_THREAD_NAME.to_owned())],
        "сессию создаёт сам поток рендера"
    );
    assert_eq!(journal.initial_targets, vec![PERIOD_60.mul_f64(FRACTION)]);
    assert_eq!(journal.reports.len(), 12, "ровно по отчёту на шаг");
    assert!(
        journal.reports.iter().all(
            |report| report.total() == Duration::from_millis(14) && report.gpu() == Some(Duration::from_millis(12))
        )
    );
    assert_eq!(status.adpf.reports_sent, 0, "кадры экрана при этом не отчитывались");

    // Камера перешла на 30 к/с: цель в живой сессии обновляется.
    rig.source.push_steps(3, PERIOD_30, Duration::from_millis(20));
    rig.wait_status(
        "смена частоты камеры не обновила цель",
        |status| status.video_path_timing.performance_hint.target == Some(PERIOD_30.mul_f64(FRACTION)),
    );
    assert_eq!(fake.journal().target_updates, vec![PERIOD_30.mul_f64(FRACTION)]);

    // Снятие взвода закрывает сессию.
    rig.source.armed.store(false, Ordering::SeqCst);
    let status = rig.wait_status(
        "сессия не закрылась после снятия взвода",
        |status| {
            status.video_path_timing.performance_hint.session == AdpfSessionState::Pending
                && status.video_path_timing.performance_hint.target.is_none()
        },
    );
    assert_eq!(status.video_path_timing.performance_hint.sessions_created, 1);
    assert_eq!(fake.journal().sessions_closed, 1);
    rig.stop();
    assert_eq!(
        fake.journal().sessions_closed,
        1,
        "остановка потока ничего не оставила открытым"
    );
}

#[test]
fn with_the_switch_off_the_steps_are_drained_but_the_platform_is_never_called() {
    let fake = FakePerformanceHints::new(FAKE_TID);
    let rig = start(VideoPerformanceHint::Off, &fake);
    rig.source.armed.store(true, Ordering::SeqCst);
    rig.source.push_steps(10, PERIOD_60, Duration::from_millis(12));
    assert!(
        wait_until(DEADLINE, || rig.source.undrained() == 0),
        "поток вычерпывает очередь работ и при выключенном переключателе (иначе она росла бы)"
    );
    let status = rig.wait_status("статус подсказки не опубликован", |status| {
        status.video_path_timing.performance_hint.mode == VideoPerformanceHint::Off
    });
    assert_eq!(
        status.video_path_timing.performance_hint.session,
        AdpfSessionState::Disabled
    );
    let journal = fake.journal();
    assert_eq!(journal.create_attempts, 0, "ни одной попытки создать сессию");
    assert!(journal.reports.is_empty());
    rig.stop();
}

#[test]
fn an_unsupported_device_gives_a_distinct_status_and_one_attempt_per_arming_not_per_step() {
    let fake = FakePerformanceHints::new(FAKE_TID);
    fake.set_behavior(FakeHintBehavior {
        create_error: Some(PerformanceHintError::Unsupported {
            reason: "тест: ADPF нет".to_owned(),
        }),
        ..FakeHintBehavior::default()
    });
    let rig = start(enabled(), &fake);
    rig.source.armed.store(true, Ordering::SeqCst);
    for _ in 0..5 {
        rig.source.push_steps(4, PERIOD_60, Duration::from_millis(12));
        assert!(wait_until(DEADLINE, || rig.source.undrained() == 0));
    }
    let status = rig.wait_status(
        "неподдерживаемое устройство не отражено в статусе",
        |status| status.video_path_timing.performance_hint.session == AdpfSessionState::Unsupported,
    );
    let hint = status.video_path_timing.performance_hint;
    assert_eq!((hint.session_create_failures, hint.reports_sent), (1, 0));
    assert_eq!(fake.journal().create_attempts, 1, "20 шагов — одна попытка");
    assert!(fake.journal().reports.is_empty());
    rig.stop();
}
