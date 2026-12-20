#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Выключенный журнал не стоит ничего: нет вызова `make`, нет файлов, нет потока.

mod common;

use std::cell::Cell;
use std::time::{Duration, Instant};

use common::{TempDir, begin, camera_frame, enable, end, service_in, start_for};
use frame_journal::{BeginOutcome, JournalConfig, JournalDesired, JournalSink};

/// Потоки процесса по именам (Linux обрезает имя до 15 байт: `fasticamera-jou`).
#[cfg(target_os = "linux")]
fn journal_thread_count() -> usize {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|entry| std::fs::read_to_string(entry.unwrap().path().join("comm")).ok())
        .filter(|name| name.trim() == "fasticamera-jou")
        .count()
}

#[cfg(not(target_os = "linux"))]
fn journal_thread_count() -> usize {
    0
}

/// Ждёт, пока потоков журнала станет `expected`, и отдаёт последний счёт (срок — 5 с). Имя потоку даёт сам поток уже
/// после старта, поэтому сразу после включения журнала он жив, но ещё безымянный: на занятой машине счёт давал 0. При
/// остановке наоборот: служба дождалась конца потока, а система убирает его из `/proc/self/task` чуть позже.
fn journal_threads_settled_at(expected: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let count = journal_thread_count();
        if count == expected || Instant::now() >= deadline {
            return count;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Один тест на файл: счёт потоков процесса не должен видеть чужие тесты.
#[test]
fn disabled_journal_costs_nothing_and_thread_follows_the_switch() {
    // Приёмник-пустышка.
    let calls = Cell::new(0);
    let sink = JournalSink::disabled();
    sink.emit_base(|| {
        calls.set(calls.get() + 1);
        camera_frame(1)
    });
    assert_eq!(calls.get(), 0);
    assert!(!sink.is_base_active());

    // Служба создана, но журнал не включали: ни потока, ни каталога, ни вызова `make`.
    let temp = TempDir::new("disabled");
    let journals = temp.path().join("flight-recorder");
    let service = service_in(&journals, JournalConfig::default());
    let live_sink = service.sink();
    live_sink.emit_base(|| {
        calls.set(calls.get() + 1);
        camera_frame(2)
    });
    assert_eq!(calls.get(), 0, "выключенный журнал не вызывает make");
    assert!(!live_sink.is_base_active());
    assert_eq!(service.begin_recording(start_for("a.mov")), BeginOutcome::Off);
    assert!(!journals.exists(), "каталог не создан");
    assert_eq!(journal_thread_count(), 0, "потока записи нет");

    // Включили: поток есть, запись идёт. Выключили: поток остановлен, `make` снова не зовётся.
    enable(&service);
    let expected = if cfg!(target_os = "linux") { 1 } else { 0 };
    assert_eq!(journal_threads_settled_at(expected), expected, "поток записи запущен");
    begin(&service, "a.mov");
    live_sink.emit_base(|| {
        calls.set(calls.get() + 1);
        camera_frame(3)
    });
    end(&service);
    assert_eq!(calls.get(), 1);

    service.set_desired(JournalDesired::disabled());
    assert_eq!(
        journal_threads_settled_at(0),
        0,
        "выключенный журнал останавливает поток"
    );
    live_sink.emit_base(|| {
        calls.set(calls.get() + 1);
        camera_frame(4)
    });
    assert_eq!(calls.get(), 1);
    assert_eq!(service.begin_recording(start_for("b.mov")), BeginOutcome::Off);
    let files: Vec<_> = std::fs::read_dir(&journals).unwrap().collect();
    assert_eq!(files.len(), 1, "только журнал записи a.mov, нового файла нет");
    std::thread::sleep(Duration::from_millis(10));
}
