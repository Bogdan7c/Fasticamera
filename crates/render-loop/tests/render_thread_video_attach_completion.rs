//! Итог подключения кодера доходит до статуса потока рендера, когда бэкенд закончил его уже ПОСЛЕ своего ответа
//! (сессия video 11a, пакет P5).
//!
//! Настоящий поток `fasticamera-render` целиком, часы кадров без тиков, поддельный бэкенд: на `AttachEncoder` он
//! отвечает `AttachInFlight` («принято, цель строится») и держит итог, пока тест его не отпустит. Проверяется то, что
//! видит приложение в `RenderStatus::video_probe_commands`:
//! * «принято, идёт» ничего не засчитывает: журнал пуст, ждущий подтверждения не получит ложный ответ;
//! * когда бэкенд закончил подключение и разбудил поток, итог (`Applied`) появляется в журнале ровно один раз и
//!   помечен как итог подключения;
//! * отказ цели доходит с причиной и отличим от успеха.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod support;

use shell_contract::time_source::SystemTimeSource;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use render_loop::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameTiming, PastPresentation, PresentOutcome,
};
use render_loop::config::RenderLoopConfig;
use render_loop::mailbox::InboxDelivery;
use render_loop::thread::{
    FrameClock, FrameWait, RenderLoop, RenderLoopHandle, RenderLoopParts, RenderWake, WakeTarget,
};
use render_loop::viewfinder::{
    EncoderAttachRequest, RecordBoundary, VideoGpuWatch, VideoProbeCommand, VideoProbeCommandKind,
    VideoProbeCommandOutcome, VideoProbeCommandRecord, VideoWorkload,
};
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::{NativeSurface, SurfaceGeneration, SurfaceSize};
use support::{FakeBackend, FakeCommands, Journal, Probe, fake_surface, wait_until};

const DEADLINE: Duration = Duration::from_secs(5);
const SIZE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};

/// Часы без тиков: поток просыпается по сроку или по пробуждению.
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

struct QuietClock(Arc<QuietClockState>);

impl QuietClock {
    fn sleep(&self, timeout: Duration, wakeable: bool) -> FrameWait {
        let mut kicked = self.0.kicked.lock().expect("замок");
        let deadline = Instant::now() + timeout;
        loop {
            if self.0.stopped.load(Ordering::SeqCst) {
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
            kicked = self
                .0
                .wakeup
                .wait_timeout(kicked, remaining.min(Duration::from_millis(5)))
                .expect("замок")
                .0;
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
        Some(Arc::new(QuietKick(Arc::clone(&self.0))))
    }
}

/// Общее состояние бэкенда и теста.
#[derive(Default)]
struct AttachScript {
    /// Сколько раз бэкенд получил `AttachEncoder`.
    attach_commands: Mutex<u32>,
    /// Итог подключения, который бэкенд «закончил»: выдаётся один раз при следующем сборе.
    finished: Mutex<Option<VideoProbeCommandOutcome>>,
    wake: Mutex<Option<RenderWake>>,
}

struct SlowAttachBackend {
    display: FakeBackend,
    script: Arc<AttachScript>,
}

impl DisplayBackend for SlowAttachBackend {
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

    fn apply_video_probe_command(&mut self, command: VideoProbeCommand) -> VideoProbeCommandOutcome {
        match command {
            VideoProbeCommand::AttachEncoder(_) => {
                *self.script.attach_commands.lock().expect("замок") += 1;
                VideoProbeCommandOutcome::AttachInFlight
            }
            VideoProbeCommand::DetachEncoder { .. } => {
                // Как настоящий бэкенд: стоп до готовности цели отменяет подключение и отвечает «отключать нечего».
                *self.script.finished.lock().expect("замок") = Some(VideoProbeCommandOutcome::AttachCancelled);
                VideoProbeCommandOutcome::NothingToDetach
            }
            other => other.unsupported(),
        }
    }

    fn drain_finished_video_probe_commands(&mut self) -> Vec<VideoProbeCommandRecord> {
        self.script
            .finished
            .lock()
            .expect("замок")
            .take()
            .map(|outcome| VideoProbeCommandRecord {
                kind: VideoProbeCommandKind::AttachEncoder,
                outcome,
            })
            .into_iter()
            .collect()
    }

    fn video_workload(&self) -> VideoWorkload {
        // Взведено: поток собирает итоги после шагов видео, как на телефоне во время записи.
        VideoWorkload::Armed
    }

    fn video_gpu_watch(&self) -> VideoGpuWatch {
        VideoGpuWatch::NothingInFlight
    }

    fn run_video_steps(&mut self, _now: MonotonicNanos) {}

    fn attach_render_wake(&mut self, wake: RenderWake) {
        *self.script.wake.lock().expect("замок") = Some(wake);
    }
}

struct Rig {
    handle: RenderLoopHandle,
    journal: Arc<Journal>,
    script: Arc<AttachScript>,
    clock: Arc<QuietClockState>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.clock.stopped.store(true, Ordering::SeqCst);
    }
}

fn start() -> Rig {
    let journal = Arc::new(Journal::default());
    let script = Arc::new(AttachScript::default());
    let clock = Arc::new(QuietClockState::default());
    let handle = RenderLoop::spawn(RenderLoopParts {
        time: SystemTimeSource::shared(),
        config: RenderLoopConfig::default(),
        backend: SlowAttachBackend {
            display: FakeBackend::new(Probe::new(Arc::clone(&journal))),
            script: Arc::clone(&script),
        },
        clock: QuietClock(Arc::clone(&clock)),
        commands: Arc::new(FakeCommands::default()),
        performance_hints: Arc::new(shell_contract::performance_hint::NoPerformanceHints::new(
            "тест без ADPF",
        )),
    })
    .expect("поток запускается");
    let inbox = handle.inbox();
    assert_eq!(
        inbox.surface_created(fake_surface(&journal, 1)),
        InboxDelivery::Delivered
    );
    inbox.surface_changed(SurfaceGeneration::new(1), SIZE);
    assert!(
        wait_until(DEADLINE, || script.wake.lock().expect("замок").is_some()),
        "бэкенд не получил пульт пробуждения"
    );
    Rig {
        handle,
        journal,
        script,
        clock,
    }
}

impl Rig {
    fn send_attach(&self) {
        let request = EncoderAttachRequest {
            surface: fake_surface(&self.journal, 9),
            expected: support_encoder_format(),
            starts_at: RecordBoundary::from_nanos(1_000),
            file_orientation: Default::default(),
        };
        assert_eq!(
            self.handle
                .inbox()
                .video_probe_command(VideoProbeCommand::AttachEncoder(request)),
            InboxDelivery::Delivered
        );
        assert!(
            wait_until(DEADLINE, || *self.script.attach_commands.lock().expect("замок") >= 1),
            "поток рендера не передал команду бэкенду"
        );
    }

    /// Бэкенд «закончил» подключение: выдаёт итог и будит поток (как служебный поток подключения).
    fn finish_attach(&self, outcome: VideoProbeCommandOutcome) {
        *self.script.finished.lock().expect("замок") = Some(outcome);
        self.script
            .wake
            .lock()
            .expect("замок")
            .clone()
            .expect("пульт получен")
            .wake_now();
    }
}

fn support_encoder_format() -> render_loop::viewfinder::EncoderFormat {
    render_loop::viewfinder::EncoderFormat {
        extent: render_loop::viewfinder::VideoProbeTargetExtent { width: 128, height: 72 },
        color_mode: render_loop::viewfinder::VideoProbeColorMode::Sdr8,
        fps: video_contract::VideoFps::Fps60,
    }
}

#[test]
fn an_in_flight_attach_counts_nothing_and_its_late_result_appears_once_as_the_attach_outcome() {
    let rig = start();
    rig.send_attach();
    // Время на то, чтобы ложный ответ «принято, идёт» (если бы он засчитывался) успел появиться в статусе.
    std::thread::sleep(Duration::from_millis(100));
    let log = rig.handle.status().video_probe_commands;
    assert_eq!(log.attach_completions, 0, "«идёт» не итог: {log:?}");
    assert_eq!(log.last_attach_encoder, None);
    assert!(log.last.is_none(), "журнал пуст до настоящего итога: {log:?}");

    rig.finish_attach(VideoProbeCommandOutcome::Applied);
    assert!(
        wait_until(DEADLINE, || rig.handle.status().video_probe_commands.attach_completions
            == 1),
        "итог подключения не дошёл до статуса: {:?}",
        rig.handle.status().video_probe_commands
    );
    let log = rig.handle.status().video_probe_commands;
    assert_eq!(log.last_attach_encoder, Some(VideoProbeCommandOutcome::Applied));
    assert_eq!(log.applied, 1, "засчитан один раз: {log:?}");
    // Повторных пробуждений нет, но поток продолжает работать: итог не размножается.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.handle.status().video_probe_commands.attach_completions, 1);
    assert_eq!(rig.handle.status().video_probe_commands.applied, 1);
}

#[test]
fn a_target_failure_reaches_the_status_with_its_reason_and_is_not_an_applied_attach() {
    let rig = start();
    rig.send_attach();
    rig.finish_attach(VideoProbeCommandOutcome::Rejected {
        reason: "swapchain не создан".to_owned(),
    });
    assert!(
        wait_until(DEADLINE, || rig.handle.status().video_probe_commands.attach_completions
            == 1),
        "итог подключения не дошёл до статуса"
    );
    let log = rig.handle.status().video_probe_commands;
    assert_eq!(
        log.last_attach_encoder,
        Some(VideoProbeCommandOutcome::Rejected {
            reason: "swapchain не создан".to_owned()
        })
    );
    assert_eq!(log.applied, 0, "отказ цели не засчитан как успех: {log:?}");
    assert_eq!(log.rejected, 1, "{log:?}");
}

#[test]
fn a_stop_that_cancels_the_pending_attach_keeps_its_own_answer_as_the_last_log_record() {
    let rig = start();
    rig.send_attach();
    assert_eq!(
        rig.handle
            .inbox()
            .video_probe_command(VideoProbeCommand::DetachEncoder {
                ends_at: RecordBoundary::from_nanos(2_000),
            }),
        InboxDelivery::Delivered
    );
    assert!(
        wait_until(DEADLINE, || rig.handle.status().video_probe_commands.attach_completions
            == 1),
        "отмена подключения не дошла до статуса"
    );
    let log = rig.handle.status().video_probe_commands;
    assert_eq!(log.last_attach_encoder, Some(VideoProbeCommandOutcome::AttachCancelled));
    // Ждущий итог стопа читает `last`: он обязан остаться записью самой команды стопа, а не отмены подключения.
    assert_eq!(
        log.last,
        Some(VideoProbeCommandRecord {
            kind: VideoProbeCommandKind::DetachEncoder,
            outcome: VideoProbeCommandOutcome::NothingToDetach,
        }),
        "{log:?}"
    );
}
