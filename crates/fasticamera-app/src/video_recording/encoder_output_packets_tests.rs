//! Тесты приёма `encoder_output`: перевод кодов и стражей, согласованность полей очереди и настоящий файл журнала.

use std::path::Path;

use frame_journal::{
    BeginOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalLayer, JournalService, LayerSet,
    RecordingJournalEnd,
};
use serde_json::Value;

use super::*;
use crate::flight_recorder::test_support::{TempDirectory, sample_start};
use crate::video_recording::journal_wire::{ABSENT_COUNT, ABSENT_NS};

/// Выдача пакета системного MP4, запись inline: очереди записи нет, у первого пакета нет и ожидания выдачи.
fn inline_wire() -> EncoderOutputWire {
    EncoderOutputWire {
        backend_code: PacketJournalBackend::WIRE_SYSTEM_MP4,
        write_mode_code: WRITE_MODE_CODE_INLINE,
        raw_pts_us: 1_000_123,
        dequeued_ns: 8_000_000_000,
        dequeue_wait_ns: 2_500_000,
        busy_ns: 4_000_000,
        release_ns: 90_000,
        handoff_wait_ns: ABSENT_NS,
        queue_depth: ABSENT_COUNT,
    }
}

/// Выдача пакета нашего муксера: слив кладёт в очередь, пишет поток Rust.
fn decoupled_wire() -> EncoderOutputWire {
    EncoderOutputWire {
        backend_code: PacketJournalBackend::WIRE_RUST_MOV,
        write_mode_code: WRITE_MODE_CODE_DECOUPLED,
        handoff_wait_ns: 0,
        queue_depth: 3,
        ..inline_wire()
    }
}

fn layer_service(directory: &Path, layers: LayerSet) -> JournalService {
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        ..JournalConfig::default()
    };
    let service = JournalService::new(config, JournalDirectory::new(directory)).expect("конфиг верен");
    service.set_desired(JournalDesired::enabled(layers));
    service
}

fn encoder_output_lines(journal_path: &Path) -> Vec<Value> {
    std::fs::read_to_string(journal_path)
        .expect("файл журнала читается")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("строка — JSON"))
        .filter(|record| record["k"] == "encoder_output")
        .collect()
}

#[test]
fn inline_wire_becomes_a_record_without_queue_fields() {
    let record = inline_wire().into_record().expect("верно");
    assert_eq!(record.backend, MuxerBackend::SystemMp4);
    assert_eq!(record.write_mode, EncoderWriteMode::Inline);
    assert_eq!(record.raw_pts_us, 1_000_123);
    assert_eq!(record.dequeued_ns, 8_000_000_000);
    assert_eq!(record.dequeue_wait_ns, Some(2_500_000));
    assert_eq!(
        record.drain,
        Some(EncoderDrainTimings {
            busy_ns: 4_000_000,
            release_ns: 90_000,
        })
    );
    assert_eq!(record.handoff_wait_ns, None);
    assert_eq!(record.queue_depth, None);
}

#[test]
fn decoupled_wire_keeps_a_zero_wait_as_a_real_value_and_the_first_packet_has_no_dequeue_wait() {
    let first_packet = EncoderOutputWire {
        dequeue_wait_ns: ABSENT_NS,
        ..decoupled_wire()
    };
    let record = first_packet.into_record().expect("верно");
    assert_eq!(record.backend, MuxerBackend::RustMov);
    assert_eq!(record.write_mode, EncoderWriteMode::Decoupled);
    assert_eq!(record.dequeue_wait_ns, None, "у первого пакета ожидания выдачи нет");
    assert_eq!(record.handoff_wait_ns, Some(0), "ноль — ожидания не было, это значение");
    assert_eq!(record.queue_depth, Some(3));
}

#[test]
fn every_backend_code_maps_to_its_journal_backend() {
    let expected = [
        (PacketJournalBackend::WIRE_SYSTEM_MP4, MuxerBackend::SystemMp4),
        (PacketJournalBackend::WIRE_RUST_MOV, MuxerBackend::RustMov),
        (PacketJournalBackend::WIRE_RUST_MP4, MuxerBackend::RustMp4),
    ];
    for (code, backend) in expected {
        let wire = EncoderOutputWire {
            backend_code: code,
            ..decoupled_wire()
        };
        assert_eq!(wire.into_record().expect("верно").backend, backend);
    }
}

#[test]
fn unknown_codes_negative_numbers_and_mismatched_queue_fields_are_errors_not_records() {
    let bad_backend = EncoderOutputWire {
        backend_code: 9,
        ..inline_wire()
    };
    assert_eq!(bad_backend.into_record(), Err(PacketWireError::UnknownBackendCode(9)));
    let bad_mode = EncoderOutputWire {
        write_mode_code: 5,
        ..inline_wire()
    };
    assert_eq!(bad_mode.into_record(), Err(PacketWireError::UnknownWriteModeCode(5)));
    let negative_busy = EncoderOutputWire {
        busy_ns: ABSENT_NS,
        ..inline_wire()
    };
    assert_eq!(
        negative_busy.into_record(),
        Err(PacketWireError::NegativeValue {
            field: "busy_ns",
            value: -1
        })
    );
    let negative_depth = EncoderOutputWire {
        queue_depth: -4,
        ..decoupled_wire()
    };
    assert_eq!(
        negative_depth.into_record(),
        Err(PacketWireError::NegativeValue {
            field: "queue_depth",
            value: -4
        })
    );
    // Очередь есть при inline и нет при decoupled — оба случая ошибка вызова.
    let inline_with_queue = EncoderOutputWire {
        handoff_wait_ns: 5,
        queue_depth: 1,
        ..inline_wire()
    };
    assert_eq!(
        inline_with_queue.into_record(),
        Err(PacketWireError::WriteModeFieldsMismatch)
    );
    let decoupled_without_queue = EncoderOutputWire {
        handoff_wait_ns: ABSENT_NS,
        queue_depth: ABSENT_COUNT,
        ..decoupled_wire()
    };
    assert_eq!(
        decoupled_without_queue.into_record(),
        Err(PacketWireError::WriteModeFieldsMismatch)
    );
}

#[test]
fn with_the_layer_on_both_modes_reach_the_journal_file_with_every_field() {
    let directory = TempDirectory::new("encoder-output-on");
    let service = layer_service(directory.path(), LayerSet::empty().with(JournalLayer::SpeedEncoder));
    let BeginOutcome::Started { path } = service.begin_recording(sample_start("VID_1.mp4")) else {
        panic!("журнал должен открыться");
    };
    let intake = EncoderOutputIntake::new();
    intake.deliver(&service.sink(), inline_wire());
    intake.deliver(&service.sink(), decoupled_wire());
    // Мусор: записи нет, счётчик вырос.
    intake.deliver(
        &service.sink(),
        EncoderOutputWire {
            write_mode_code: 7,
            ..inline_wire()
        },
    );
    let _ = service.end_recording(RecordingJournalEnd::now());

    let lines = encoder_output_lines(&path);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["backend"], "system_mp4");
    assert_eq!(lines[0]["write_mode"], "inline");
    assert_eq!(lines[0]["raw_pts_us"], 1_000_123);
    assert_eq!(lines[0]["dequeued_ns"], 8_000_000_000_i64);
    assert_eq!(lines[0]["dequeue_wait_ns"], 2_500_000);
    assert_eq!(lines[0]["busy_ns"], 4_000_000);
    assert_eq!(lines[0]["release_ns"], 90_000);
    assert!(lines[0].get("handoff_wait_ns").is_none());
    assert!(lines[0].get("queue_depth").is_none());
    assert_eq!(lines[1]["backend"], "rust_mov");
    assert_eq!(lines[1]["write_mode"], "decoupled");
    assert_eq!(lines[1]["handoff_wait_ns"], 0);
    assert_eq!(lines[1]["queue_depth"], 3);
    assert_eq!(intake.rejected_count(), 1);
}

#[test]
fn with_the_layer_off_nothing_is_written_parsed_or_counted() {
    let directory = TempDirectory::new("encoder-output-off");
    let service = layer_service(directory.path(), LayerSet::empty());
    let BeginOutcome::Started { path } = service.begin_recording(sample_start("VID_2.mp4")) else {
        panic!("журнал должен открыться");
    };
    let intake = EncoderOutputIntake::new();
    intake.deliver(&service.sink(), inline_wire());
    intake.deliver(
        &service.sink(),
        EncoderOutputWire {
            backend_code: 42,
            ..inline_wire()
        },
    );
    let _ = service.end_recording(RecordingJournalEnd::now());

    assert!(encoder_output_lines(&path).is_empty());
    assert_eq!(intake.rejected_count(), 0, "слой не влияет на счёт отвергнутых");
}

#[test]
fn a_disabled_journal_does_not_count_anything() {
    let directory = TempDirectory::new("encoder-output-disabled");
    let service = layer_service(directory.path(), LayerSet::empty().with(JournalLayer::SpeedEncoder));
    service.set_desired(JournalDesired::disabled());
    let intake = EncoderOutputIntake::new();
    intake.deliver(
        &service.sink(),
        EncoderOutputWire {
            backend_code: 42,
            ..inline_wire()
        },
    );
    assert_eq!(intake.rejected_count(), 0);
}
