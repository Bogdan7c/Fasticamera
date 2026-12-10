//! Ожидатель завершений GPU: событие на каждое завершение сабмита, без опроса, остановка без зависания.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале; хелперы вне #[test] clippy не считает тестовым кодом"
)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ash::vk;
use common::{assert_no_validation_errors, gpu_context_or_skip};
use gpu_vulkan::sync::{CompletionWatchHealth, GpuCompletionWatch, QueueSubmission};

const STAGE: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::ALL_COMMANDS;

fn wait_for(deadline: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    condition()
}

#[test]
fn every_completed_submit_wakes_the_callback_and_an_idle_watch_never_does() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let wakes = Arc::new(AtomicU64::new(0));
    let watch = {
        let wakes = Arc::clone(&wakes);
        GpuCompletionWatch::spawn(&context, move || {
            wakes.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap()
    };
    assert_eq!(watch.health(), CompletionWatchHealth::Running);

    // Без сабмитов событий нет: поток не опрашивает.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "в покое ожидатель молчит");

    // Каждый разнесённый во времени сабмит даёт ровно одно событие.
    for round in 1..=5_u64 {
        let value = watch.next_value();
        assert_eq!(value, round);
        QueueSubmission::new()
            .signal_timeline(watch.timeline(), value, STAGE)
            .submit(&context)
            .unwrap();
        watch.note_submitted(value);
        assert!(
            wait_for(Duration::from_secs(5), || wakes.load(Ordering::SeqCst) == round),
            "завершение сабмита {round} не разбудило: событий {}",
            wakes.load(Ordering::SeqCst)
        );
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(wakes.load(Ordering::SeqCst), round, "лишних событий нет");
    }

    // Пачка сабмитов подряд: событий не больше, чем сабмитов, и хотя бы одно.
    let before = wakes.load(Ordering::SeqCst);
    for _ in 0..4 {
        let value = watch.next_value();
        QueueSubmission::new()
            .signal_timeline(watch.timeline(), value, STAGE)
            .submit(&context)
            .unwrap();
        watch.note_submitted(value);
    }
    assert!(wait_for(Duration::from_secs(5), || {
        watch.timeline().completed_value().unwrap() == 9
    }));
    std::thread::sleep(Duration::from_millis(20));
    let batch = wakes.load(Ordering::SeqCst) - before;
    assert!((1..=4).contains(&batch), "на 4 сабмита пришло {batch} событий");

    drop(watch);
    assert_eq!(context.live_objects(), baseline, "ожидатель не оставил объектов Vulkan");
    assert_no_validation_errors(&context);
}

#[test]
fn dropping_the_watch_with_unfinished_expectations_does_not_hang() {
    let Some(context) = gpu_context_or_skip() else { return };
    let watch = GpuCompletionWatch::spawn(&context, || {}).unwrap();
    // Ожидатель сообщили о сабмите, которого не будет (значение недостижимо): поток ждёт, остановка всё равно быстрая.
    watch.note_submitted(42);
    std::thread::sleep(Duration::from_millis(30));
    let started = Instant::now();
    drop(watch);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "остановка ожидателя заняла {:?}",
        started.elapsed()
    );
    assert_no_validation_errors(&context);
}

#[test]
fn the_callback_fires_within_a_millisecond_or_so_of_the_gpu_signal() {
    let Some(context) = gpu_context_or_skip() else { return };
    let signal_moment = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let latencies = Arc::new(std::sync::Mutex::new(Vec::<Duration>::new()));
    let watch = {
        let signal_moment = Arc::clone(&signal_moment);
        let latencies = Arc::clone(&latencies);
        GpuCompletionWatch::spawn(&context, move || {
            let woke_at = Instant::now();
            if let Some(signalled_at) = signal_moment.lock().unwrap().take() {
                latencies.lock().unwrap().push(woke_at.duration_since(signalled_at));
            }
        })
        .unwrap()
    };

    // Значение сигналим с CPU в известный момент: так задержка «сигнал -> колбэк» измеряется без шума работы GPU.
    for _ in 0..30 {
        let value = watch.next_value();
        watch.note_submitted(value);
        // Дать ожидателю встать на ожидание значения.
        std::thread::sleep(Duration::from_millis(3));
        *signal_moment.lock().unwrap() = Some(Instant::now());
        watch.timeline().signal_from_cpu(value).unwrap();
        assert!(
            wait_for(Duration::from_secs(5), || latencies.lock().unwrap().len() as u64
                == value),
            "колбэк не вызван на значение {value}"
        );
    }

    let mut measured = latencies.lock().unwrap().clone();
    measured.sort();
    let median = measured[measured.len() / 2];
    let worst = *measured.last().unwrap();
    assert!(
        median < Duration::from_millis(1),
        "медианная задержка события {median:?} (все: {measured:?})"
    );
    assert!(
        worst < Duration::from_millis(5),
        "худшая задержка события {worst:?} (все: {measured:?})"
    );
}

#[test]
fn dropping_the_watch_waits_for_a_submit_that_still_signals_its_semaphore_and_leaves_no_validation_errors() {
    use gpu_vulkan::sync::TimelineSemaphore;

    let Some(context) = gpu_context_or_skip() else { return };
    let watch = GpuCompletionWatch::spawn(&context, || {}).unwrap();
    // Сабмит ждёт ворота (их открывает другой поток через 150 мс), а потом сигналит семафор ожидателя.
    let gate = Arc::new(TimelineSemaphore::new(&context, 0).unwrap());
    let value = watch.next_value();
    QueueSubmission::new()
        .wait_for_timeline(&gate, 1, STAGE)
        .signal_timeline(watch.timeline(), value, STAGE)
        .submit(&context)
        .unwrap();
    watch.note_submitted(value);
    let opener = {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            gate.signal_from_cpu(1).unwrap();
        })
    };

    let started = Instant::now();
    drop(watch);
    let waited = started.elapsed();
    opener.join().unwrap();

    assert!(
        waited >= Duration::from_millis(100),
        "Drop обязан дождаться сабмита, сигналящего семафор (ждал {waited:?}): иначе семафор уничтожен под GPU"
    );
    assert_no_validation_errors(&context);
}
