#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Номер файла журнала (FR36): продюсер по нему замечает «начался новый файл» и повторяет своё состояние.
//! Проверяется то, что видит продюсер: когда номер меняется и в каком файле оказывается запись, отданная после смены.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, service_in, start_for};
use frame_journal::{BeginOutcome, EndOutcome, JournalSink, RecordingJournalEnd};

#[test]
fn a_disabled_sink_has_a_constant_epoch() {
    let sink = JournalSink::disabled();
    let first = sink.file_epoch();
    assert_eq!(sink.file_epoch(), first);
    assert_eq!(sink.clone().file_epoch(), first);
}

/// Номер меняется ровно тогда, когда служба действительно открыла файл: не на включение журнала, не на отказ начать
/// запись (выключен журнал, запись уже идёт) и не на конец записи; каждый новый файл даёт номер, которого раньше не было.
#[test]
fn epoch_changes_exactly_when_a_file_is_opened() {
    let temp = TempDir::new("file-epoch");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink();
    let mut seen = vec![sink.file_epoch()];

    // Журнал выключен: начало записи отказано, номер прежний.
    assert!(matches!(
        service.begin_recording(start_for("off.mov")),
        BeginOutcome::Off
    ));
    assert_eq!(sink.file_epoch(), seen[0], "отказ `Off` номер не меняет");

    enable(&service);
    assert_eq!(sink.file_epoch(), seen[0], "включение журнала номер не меняет");

    begin(&service, "one.mov");
    let first_file = sink.file_epoch();
    assert_ne!(first_file, seen[0], "открытый файл меняет номер");
    seen.push(first_file);

    // Запись уже идёт: второе начало отказано и номер не трогает.
    assert!(matches!(
        service.begin_recording(start_for("two.mov")),
        BeginOutcome::AlreadyRecording
    ));
    assert_eq!(
        sink.file_epoch(),
        first_file,
        "отказ `AlreadyRecording` номер не меняет"
    );

    end(&service);
    assert_eq!(sink.file_epoch(), first_file, "конец записи номер не меняет");
    assert!(matches!(
        service.end_recording(RecordingJournalEnd::now()),
        EndOutcome::NotRecording
    ));
    assert_eq!(sink.file_epoch(), first_file, "отказ `NotRecording` номер не меняет");

    begin(&service, "three.mov");
    let second_file = sink.file_epoch();
    assert!(
        !seen.contains(&second_file),
        "второй файл — номер, которого ещё не было"
    );
    end(&service);
}

/// Запись, отданная после того, как продюсер заметил новый номер, лежит в ЭТОМ файле после предыстории — не в
/// предыстории и не теряется. Продюсер работает на своём потоке и не знает, когда служба начнёт файл.
#[test]
fn a_record_emitted_after_seeing_the_new_epoch_lands_in_the_new_file_after_the_prehistory() {
    const MARKER_SEQ: u64 = 9_999;
    let temp = TempDir::new("file-epoch-order");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();
    let stop = Arc::new(AtomicBool::new(false));

    let producer = {
        let sink = sink.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut remembered = sink.file_epoch();
            let mut seq = 0;
            while !stop.load(Ordering::Relaxed) {
                seq += 1;
                sink.emit_base(|| camera_frame(seq));
                if sink.file_epoch() != remembered {
                    remembered = sink.file_epoch();
                    // Повтор состояния: ровно то, что делает камера на первом кадре нового файла.
                    sink.emit_base(|| camera_frame(MARKER_SEQ));
                }
                std::thread::sleep(Duration::from_micros(300));
            }
        })
    };
    // Предыстория наполнена живым потоком записей.
    std::thread::sleep(Duration::from_millis(100));
    let path = begin(&service, "order.mov");
    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::Relaxed);
    producer.join().unwrap();
    end(&service);

    let lines = read_lines(&path);
    let prehistory = lines[0]["prehistory_records"].as_u64().unwrap() as usize;
    assert!(prehistory > 0, "предыстория не пуста: проверка порядка осмысленна");
    let marker_positions: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line["k"] == "camera_frame" && line["seq"] == MARKER_SEQ)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        marker_positions.len(),
        1,
        "повтор после смены номера записан ровно один раз"
    );
    assert!(
        marker_positions[0] > prehistory,
        "повтор лежит после предыстории (строки 1..={prehistory}), а не в ней: позиция {}",
        marker_positions[0]
    );
}
