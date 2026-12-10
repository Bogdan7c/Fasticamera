//! Слот подключения кодера: отсутствующее подключение, служебный поток под замком теста, готовый приёмник, отказ
//! цели, падение служебного потока, отмена с освобождением приёмника и учёт замеров. GPU не нужен: приёмник
//! подставной, а «долгое построение» держит замок, который открывает тест (не сон: тест не зависит от нагрузки машины).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ash::vk;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderError};

use super::*;
use crate::viewfinder::VideoProbeTargetExtent;

/// Не дольше стольки ждём асинхронного события в тестах (машина под нагрузкой других сборок).
const PATIENCE: Duration = Duration::from_secs(20);

/// Подставной приёмник: умеет только сообщить, что его отпустили (`detach`).
struct ReleasableSink {
    released: Arc<AtomicBool>,
    stages: Option<EncoderTargetBuildStages>,
}

impl VideoProbeSinkBackend for ReleasableSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        VideoProbeTargetExtent { width: 64, height: 64 }
    }
    fn display_timing_supported(&self) -> bool {
        false
    }
    fn acquire_nonblocking(&mut self, _lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        Ok(VideoEncoderAcquire::Busy)
    }
    fn record_compose(
        &mut self,
        _command_buffer: vk::CommandBuffer,
        _acquired: AcquiredEncoderImage,
        _source: SampledImageView,
        _source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        Ok(())
    }
    fn collect_slot(&mut self, _lane: usize) -> Result<(), GpuError> {
        Ok(())
    }
    fn queue_present(
        &mut self,
        _acquired: AcquiredEncoderImage,
        _present_id: u32,
        _sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        Ok(())
    }
    fn mark_acquire_tainted(&mut self) {}
    fn detach(self: Box<Self>) -> Result<(), String> {
        self.released.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn build_stages(&self) -> Option<EncoderTargetBuildStages> {
        self.stages
    }
}

fn request() -> AttachRequestFacts {
    AttachRequestFacts {
        starts_at: RecordBoundary::from_nanos(1_000),
        file_orientation: VideoOrientationHint::default(),
    }
}

/// Замок построения: пока тест не пошлёт `()`, служебный поток стоит внутри построения.
fn gated_build(
    sink: impl FnOnce() -> SinkBuildResult + Send + 'static,
) -> (EncoderSinkBuild, Sender<()>, Arc<AtomicBool>) {
    let (open, gate) = channel::<()>();
    let started = Arc::new(AtomicBool::new(false));
    let started_in_job = Arc::clone(&started);
    let build: EncoderSinkBuild = Box::new(move || {
        started_in_job.store(true, Ordering::SeqCst);
        // Ждём открытия замка (или закрытия отправителя) не дольше терпения теста.
        let _ = gate.recv_timeout(PATIENCE);
        sink()
    });
    (build, open, started)
}

/// Опрашивает слот, пока не получит не-`Building` (не дольше терпения теста).
fn poll_until_settled(slot: &mut EncoderAttachSlot) -> AttachPoll {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match slot.poll() {
            AttachPoll::Building if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            other => return other,
        }
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn without_an_attach_the_slot_is_idle_and_cancel_changes_nothing() {
    let mut slot = EncoderAttachSlot::default();
    assert!(!slot.is_in_flight());
    assert!(matches!(slot.poll(), AttachPoll::Idle));
    assert!(!slot.cancel(), "отменять нечего");
    assert!(slot.drain_finished().is_empty(), "ни одного итога без подключения");
}

#[test]
fn the_caller_is_not_blocked_while_the_target_builds_and_gets_the_sink_when_it_is_ready() {
    let released = Arc::new(AtomicBool::new(false));
    let stages = EncoderTargetBuildStages {
        swapchain_create: Duration::from_millis(5),
        total: Duration::from_millis(9),
        ..EncoderTargetBuildStages::default()
    };
    let (build, open_gate, job_started) = gated_build({
        let released = Arc::clone(&released);
        move || {
            Ok(Box::new(ReleasableSink {
                released,
                stages: Some(stages),
            }))
        }
    });
    let mut slot = EncoderAttachSlot::default();

    let begin_started = Instant::now();
    slot.begin(build, request(), begin_started).expect("задание запущено");
    assert!(
        begin_started.elapsed() < PATIENCE / 2,
        "begin не ждёт построения: замок ещё закрыт, а вызов уже вернулся"
    );
    assert!(slot.is_in_flight());
    wait_until(
        "служебный поток вошёл в построение",
        || job_started.load(Ordering::SeqCst),
    );
    assert!(
        matches!(slot.poll(), AttachPoll::Building),
        "цель строится: опрос не ждёт"
    );
    assert!(slot.drain_finished().is_empty(), "итога пока нет");

    open_gate.send(()).expect("замок открыт");
    let AttachPoll::Ready(ready) = poll_until_settled(&mut slot) else {
        panic!("после открытия замка приёмник должен быть готов");
    };
    assert!(!slot.is_in_flight(), "готовый приёмник вышел из слота");
    assert_eq!(ready.request.starts_at, RecordBoundary::from_nanos(1_000));
    assert_eq!(
        ready.measurements.build_stages, stages,
        "стадии построения дошли до замеров"
    );
    // Служебный поток стоял на замке теста, пока тот убеждался, что опрос не ждёт: его работа не нулевая.
    assert!(ready.measurements.job_total > Duration::ZERO, "работа задания измерена");
    assert!(
        ready.measurements.command_on_render_thread < PATIENCE / 2,
        "синхронная часть команды измерена и не включает построение"
    );
    assert!(
        !released.load(Ordering::SeqCst),
        "готовый приёмник не отпускается слотом"
    );
    assert!(
        slot.drain_finished().is_empty(),
        "итог установки записывает владелец пути, не слот"
    );
}

#[test]
fn a_target_failure_becomes_one_rejected_record_with_the_reason_and_frees_the_slot() {
    let mut slot = EncoderAttachSlot::default();
    let (build, open_gate, _started) = gated_build(|| {
        Err(VideoProbeCommandOutcome::Rejected {
            reason: "поверхность отклонена драйвером".to_owned(),
        })
    });
    slot.begin(build, request(), Instant::now()).expect("задание запущено");
    open_gate.send(()).expect("замок открыт");

    assert!(matches!(poll_until_settled(&mut slot), AttachPoll::Failed));
    assert!(!slot.is_in_flight());
    assert_eq!(
        slot.drain_finished(),
        vec![VideoProbeCommandRecord {
            kind: VideoProbeCommandKind::AttachEncoder,
            outcome: VideoProbeCommandOutcome::Rejected {
                reason: "поверхность отклонена драйвером".to_owned()
            },
        }],
        "причина сбоя цели доходит до журнала без изменений"
    );
    assert!(slot.drain_finished().is_empty(), "итог выдаётся один раз");
}

#[test]
fn a_panic_in_the_helper_thread_is_a_rejected_record_not_a_hang() {
    let mut slot = EncoderAttachSlot::default();
    let build: EncoderSinkBuild = Box::new(|| panic!("подставной сбой построения цели"));
    slot.begin(build, request(), Instant::now()).expect("задание запущено");

    assert!(matches!(poll_until_settled(&mut slot), AttachPoll::Failed));
    let finished = slot.drain_finished();
    assert_eq!(finished.len(), 1);
    assert!(
        matches!(&finished[0].outcome, VideoProbeCommandOutcome::Rejected { reason } if reason.contains("без результата")),
        "{finished:?}"
    );
}

#[test]
fn a_second_attach_while_one_is_in_flight_is_refused_and_does_not_disturb_the_first() {
    let mut slot = EncoderAttachSlot::default();
    let (first, open_gate, _started) = gated_build(|| {
        Ok(Box::new(ReleasableSink {
            released: Arc::new(AtomicBool::new(false)),
            stages: None,
        }))
    });
    slot.begin(first, request(), Instant::now())
        .expect("первое подключение");

    let second: EncoderSinkBuild = Box::new(|| panic!("второе построение не должно запускаться"));
    let refusal = slot
        .begin(second, request(), Instant::now())
        .expect_err("второе отклонено");
    assert_eq!(refusal, VideoProbeCommandOutcome::AlreadyAttached);
    assert!(slot.is_in_flight(), "первое подключение живо");

    open_gate.send(()).expect("замок открыт");
    assert!(matches!(poll_until_settled(&mut slot), AttachPoll::Ready(_)));
}

#[test]
fn cancel_while_building_records_a_cancellation_and_the_helper_releases_the_sink_it_finishes() {
    let released = Arc::new(AtomicBool::new(false));
    let mut slot = EncoderAttachSlot::default();
    let (build, open_gate, job_started) = gated_build({
        let released = Arc::clone(&released);
        move || Ok(Box::new(ReleasableSink { released, stages: None }))
    });
    slot.begin(build, request(), Instant::now()).expect("задание запущено");
    wait_until(
        "служебный поток вошёл в построение",
        || job_started.load(Ordering::SeqCst),
    );

    assert!(slot.cancel(), "подключение было в полёте");
    assert!(!slot.is_in_flight());
    assert!(
        matches!(slot.poll(), AttachPoll::Idle),
        "после отмены опрашивать нечего"
    );
    assert_eq!(
        slot.drain_finished(),
        vec![VideoProbeCommandRecord {
            kind: VideoProbeCommandKind::AttachEncoder,
            outcome: VideoProbeCommandOutcome::AttachCancelled,
        }]
    );
    assert!(!slot.cancel(), "повторная отмена ничего не меняет");
    assert!(slot.drain_finished().is_empty());

    // Построение заканчивается уже после отмены: приёмник никому не нужен, и его отпускает сам служебный поток.
    assert!(!released.load(Ordering::SeqCst), "пока цель строится, отпускать нечего");
    open_gate.send(()).expect("замок открыт");
    wait_until(
        "брошенный приёмник отпущен служебным потоком",
        || released.load(Ordering::SeqCst),
    );
}

#[test]
fn dropping_the_slot_while_building_releases_the_sink_without_a_record() {
    let released = Arc::new(AtomicBool::new(false));
    let (build, open_gate, job_started) = gated_build({
        let released = Arc::clone(&released);
        move || Ok(Box::new(ReleasableSink { released, stages: None }))
    });
    let mut slot = EncoderAttachSlot::default();
    slot.begin(build, request(), Instant::now()).expect("задание запущено");
    wait_until(
        "служебный поток вошёл в построение",
        || job_started.load(Ordering::SeqCst),
    );

    drop(slot); // сессия закрыта (surface потеряна), пока цель строится
    open_gate.send(()).expect("замок открыт");
    wait_until("приёмник закрытой сессии отпущен", || {
        released.load(Ordering::SeqCst)
    });
}

#[test]
fn the_helper_wakes_the_render_thread_when_the_target_is_ready() {
    use crate::thread::WakeTarget;
    struct Counter(Mutex<u32>);
    impl WakeTarget for Counter {
        fn wake(&self) {
            *self.0.lock().expect("счётчик") += 1;
        }
    }
    let counter = Arc::new(Counter(Mutex::new(0)));
    let mut slot = EncoderAttachSlot::default();
    slot.set_wake(RenderWake::new(vec![Arc::clone(&counter) as Arc<dyn WakeTarget>]));
    let (build, open_gate, _started) = gated_build(|| {
        Ok(Box::new(ReleasableSink {
            released: Arc::new(AtomicBool::new(false)),
            stages: None,
        }))
    });
    slot.begin(build, request(), Instant::now()).expect("задание запущено");
    assert_eq!(
        *counter.0.lock().expect("счётчик"),
        0,
        "пока цель строится, поток не будят"
    );

    open_gate.send(()).expect("замок открыт");
    wait_until("поток рендера разбужен", || {
        *counter.0.lock().expect("счётчик") >= 1
    });
    assert!(matches!(poll_until_settled(&mut slot), AttachPoll::Ready(_)));
}
