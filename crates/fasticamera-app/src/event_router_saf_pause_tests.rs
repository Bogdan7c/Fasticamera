//! Пауза под нашим же SAF-пикером: причина различается явно, камера отпускается (решение W5), порядок «запись → камера».

use camera_contract::control::CaptureIntent;
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_core::{CameraState, ClosedReason};
use shell_contract::commands::CommandOutcome;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickAcceptance, SafPickOutcome, SafPickRequest, SafPickResult,
    SafStorageService, SafVolumeExpectation,
};

use super::*;
use crate::saf_picker_broker::{SafPickerBroker, SafRequestOutcome};

/// Платформа, которая открывает каждый пикер.
struct AcceptingSafShell;

impl SafStorageService for AcceptingSafShell {
    fn request_directory_tree(&self, _request: &SafPickRequest) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn inspect_directory_tree(&self, _tree_uri: &str, _expectation: SafVolumeExpectation) -> SafDirectoryProbe {
        SafDirectoryProbe::PermissionMissing
    }

    fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
        Vec::new()
    }

    fn release_persisted_grant(&self, _tree_uri: &str) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

/// Камера открыта и идёт поток — чтобы выпуск на паузе было видно по закрытому устройству.
fn stream_wide(harness: &Harness) {
    let handle = harness.rig().handle();
    handle.open(CameraTarget::Role(LensRole::Wide)).expect("open");
    handle
        .configure(StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::FourByThree,
            frame_rate: TargetFrameRate::new(30).expect("30 к/с"),
        })
        .expect("configure");
    handle.start_streaming(CaptureIntent::Preview).expect("start");
    harness.rig().wait_streaming();
}

fn harness_with_saf_picker() -> (Harness, SafPickerBroker) {
    let mut harness = harness(ScenarioConfig::default());
    let broker = SafPickerBroker::new(Arc::new(AcceptingSafShell));
    harness.router.set_saf_picker(broker.clone());
    (harness, broker)
}

#[test]
fn pause_under_own_picker_is_typed_and_releases_the_camera() {
    let (mut harness, broker) = harness_with_saf_picker();
    harness.deliver(ShellEvent::Resumed);
    stream_wide(&harness);
    assert!(harness.rig().control.is_device_open());
    let request = broker.new_request(None);
    assert_eq!(
        broker.request(request.clone(), &SafPickAcceptance::any_directory()),
        SafRequestOutcome::Shown
    );

    harness.deliver(ShellEvent::Paused);

    let counters = harness.router.pause_sequence_counters();
    assert_eq!((counters.pauses_own_picker, counters.pauses_left_foreground), (1, 0));
    // Выбранный путь — выпуск: движок действительно закрыл камеру как «приложение в фоне».
    let closed = harness.rig().wait_state("closed");
    assert_eq!(
        closed.state,
        CameraState::Closed {
            reason: ClosedReason::AppInBackground
        }
    );
    assert!(
        !harness.rig().control.is_device_open(),
        "под пикером устройство закрыто"
    );

    // Пикер ответил — следующая пауза уже обычная.
    broker.deliver_platform_result(SafPickResult {
        id: request.id,
        outcome: SafPickOutcome::Cancelled,
    });
    harness.deliver(ShellEvent::Resumed);
    // Возврат из пикера восстанавливает поток (холодное переоткрытие движком).
    harness.rig().wait_streaming();
    assert!(
        harness.rig().control.is_device_open(),
        "после пикера поток восстановлен"
    );
    harness.deliver(ShellEvent::Paused);
    let counters = harness.router.pause_sequence_counters();
    assert_eq!((counters.pauses_own_picker, counters.pauses_left_foreground), (1, 1));
}

#[test]
fn pause_requests_recording_stop_before_camera_leaves_foreground() {
    let (mut harness, _broker) = harness_with_saf_picker();
    let signal = crate::video_recording::VideoInterruptSignal::new();
    harness.router.set_video_interrupt(Some(signal.clone()));
    harness.deliver(ShellEvent::Resumed);
    stream_wide(&harness);

    harness.deliver(ShellEvent::Paused);

    // Просьба остановить запись выставлена с причиной ухода с переднего плана…
    assert_eq!(
        signal.take(),
        Some(video_contract::VideoStopReason::LifecycleInterrupted)
    );
    // …и камера отпущена сразу после неё: служба видеозаписи ничего не пишет (`Idle`), ждать нечего.
    assert_eq!(harness.router.pause_sequence_counters().released_immediately, 1);
    harness.rig().wait_state("closed");
    assert!(!harness.rig().control.is_device_open());
}

/// Приёмник, который отказывает, пока тест его не «включит» (очередь экрана полна / экран переустанавливается).
#[derive(Clone, Default)]
struct RefusingThenAcceptingSink {
    accepting: Arc<std::sync::atomic::AtomicBool>,
    received: Arc<Mutex<Vec<SafPickResult>>>,
}

impl crate::saf_picker_broker::SafResultSink for RefusingThenAcceptingSink {
    fn deliver(&self, result: SafPickResult) -> crate::saf_picker_broker::SafSinkDelivery {
        use crate::saf_picker_broker::SafSinkDelivery;
        if self.accepting.load(std::sync::atomic::Ordering::SeqCst) {
            self.received.lock().unwrap().push(result);
            SafSinkDelivery::Accepted
        } else {
            SafSinkDelivery::Undelivered
        }
    }
}

/// Припаркованный ответ пикера доходит до экрана по такту маршрутизатора — без нового события платформы.
#[test]
fn router_tick_redelivers_a_parked_picker_result_once_the_sink_accepts_again() {
    let (mut harness, broker) = harness_with_saf_picker();
    let sink = RefusingThenAcceptingSink::default();
    broker.set_sink(Arc::new(sink.clone()));
    let request = broker.new_request(None);
    broker.request(request.clone(), &SafPickAcceptance::any_directory());
    let picked = SafPickResult {
        id: request.id,
        outcome: SafPickOutcome::Cancelled,
    };

    // Ответ платформы приходит событием; приёмник отказывает — ответ припаркован, запрос закрыт.
    harness.deliver(ShellEvent::SafDirectoryPicked(picked.clone()));
    assert!(sink.received.lock().unwrap().is_empty());
    assert_eq!(broker.stats().undelivered_results, 1);
    assert_eq!(broker.in_flight_request(), None);

    // Приёмник снова принимает; никаких событий нет — только такт маршрутизатора.
    sink.accepting.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(harness.router.step(Duration::ZERO), RouterStep::Idle));

    assert_eq!(*sink.received.lock().unwrap(), vec![picked]);
    assert_eq!(broker.stats().redelivered_results, 1);
}
