#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! «Время железа» (sim-11): заголовок называет набор записей, читатель входов отдаёт `answers_taken` и переполнение
//! очереди и не отдаёт судьбу ответа и прочие потери.

mod common;

use common::{TempDir, begin, enable, end, read_lines, service_in};
use frame_journal::input_reader::{
    JournalInput, JournalInputs, PaceRecords, parse_journal_inputs, read_journal_inputs,
};
use frame_journal::record::{
    AlignmentFate, AnswerFateRecord, AnswersTakenRecord, BaseRecord, EventRecord, FrameDiscardPlace, FrameKey,
    FrameLostReason, FrameSkipReason, GpuTimeFate, MeteringFate, PACE_RECORDS_VERSION, QueueOverflowInput, ShadowsFate,
};
use serde_json::json;

fn lost(reason: FrameLostReason, seq: u64) -> BaseRecord {
    BaseRecord::Event(EventRecord::FrameLost {
        reason,
        seq: Some(seq),
        sensor_ns: Some(i64::try_from(seq).unwrap() * 1_000),
        pts_ns: None,
        lost_frames: None,
        frame_number: None,
        place: None,
    })
}

/// Переполнение окна «взгляда вперёд»: та же причина, но с местом.
fn lost_in_stabilizer_window(seq: u64) -> BaseRecord {
    let BaseRecord::Event(EventRecord::FrameLost {
        reason, seq, sensor_ns, ..
    }) = lost(FrameLostReason::QueueOverflow, seq)
    else {
        unreachable!("lost строит только потерю")
    };
    BaseRecord::Event(EventRecord::FrameLost {
        reason,
        seq,
        sensor_ns,
        pts_ns: None,
        lost_frames: None,
        frame_number: None,
        place: Some(FrameDiscardPlace::StabilizerLookAhead),
    })
}

#[test]
fn the_reader_gets_the_hardware_times_and_not_the_decisions_about_them() {
    let temp = TempDir::new("pace-records");
    let service = service_in(temp.path(), common::fast_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "pace.mov");
    let answers = AnswersTakenRecord {
        source: FrameKey {
            seq: 1,
            sensor_ns: 1_000,
        },
        taken_on: FrameKey {
            seq: 2,
            sensor_ns: 2_000,
        },
    };
    sink.emit_base(|| BaseRecord::AnswersTaken(answers));
    sink.emit_base(|| {
        BaseRecord::AnswerFate(AnswerFateRecord {
            source: answers.source,
            metering: MeteringFate::StreamStale,
            alignment: AlignmentFate::Stale,
            shadows: ShadowsFate::WithheldLedLight,
            gpu_time: GpuTimeFate::Absent,
        })
    });
    sink.emit_base(|| lost(FrameLostReason::QueueOverflow, 3));
    sink.emit_base(|| lost(FrameLostReason::EncoderBusy, 4));
    sink.emit_base(|| lost_in_stabilizer_window(6));
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::FrameSkipped {
            seq: 5,
            sensor_ns: 5_000,
            reason: FrameSkipReason::FlashStill,
        })
    });
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["pace_records"], PACE_RECORDS_VERSION);
    assert_eq!(lines[0]["schema"], 3, "набор схему не меняет");
    let line_of = |kind: &str| lines.iter().find(|line| line["k"] == kind).unwrap().clone();
    let fate = line_of("answer_fate");
    assert_eq!(fate["source"], json!({"seq": 1, "sensor_ns": 1_000}));
    assert_eq!(
        [
            &fate["metering"],
            &fate["alignment"],
            &fate["shadows"],
            &fate["gpu_time"]
        ],
        ["stream_stale", "stale", "withheld_led_light", "absent"]
    );
    let skipped = lines.iter().find(|line| line["event"] == "frame_skipped").unwrap();
    assert_eq!(
        (&skipped["seq"], &skipped["reason"]),
        (&json!(5), &json!("flash_still"))
    );

    let JournalInputs::Available {
        lines: inputs,
        skipped_by_kind,
        pace_records,
        ..
    } = read_journal_inputs(&path).unwrap()
    else {
        panic!("ждали входы");
    };
    assert_eq!(
        pace_records,
        PaceRecords::Written {
            version: PACE_RECORDS_VERSION
        }
    );
    let read: Vec<JournalInput> = inputs.into_iter().map(|line| line.input).collect();
    assert_eq!(
        read,
        [
            JournalInput::AnswersTaken(answers),
            JournalInput::QueueOverflow(QueueOverflowInput {
                seq: Some(3),
                sensor_ns: Some(3_000),
            }),
        ],
        "ни судьба ответа, ни занятый кодер, ни окно стабилизатора, ни намеренный пропуск входами не стали"
    );
    // Обе потери переполнения записаны; место называет только вторую, первая — в прежнем виде.
    let overflows: Vec<_> = lines
        .iter()
        .filter(|line| line["reason"] == "queue_overflow")
        .map(|line| (line["seq"].clone(), line.get("place").cloned()))
        .collect();
    assert_eq!(
        overflows,
        [(json!(3), None), (json!(6), Some(json!("stabilizer_look_ahead")))]
    );
    assert_eq!(skipped_by_kind["answer_fate"], 1);
    assert_eq!(skipped_by_kind["event/frame_lost"], 2);
    assert_eq!(skipped_by_kind["event/frame_skipped"], 1);
}

#[test]
fn a_journal_of_an_older_build_says_it_has_no_pace_records() {
    let text = "{\"k\":\"header\",\"schema\":3}\n\
        {\"k\":\"event\",\"t\":5,\"n\":1,\"event\":\"frame_lost\",\"reason\":\"queue_overflow\",\"sensor_ns\":7}\n";

    let JournalInputs::Available {
        lines, pace_records, ..
    } = parse_journal_inputs(text).unwrap()
    else {
        panic!("ждали входы");
    };

    assert_eq!(pace_records, PaceRecords::NotWritten);
    // Потеря старой сборки без номера кадра всё равно читается: ключ у неё — метка сенсора.
    assert_eq!(
        lines[0].input,
        JournalInput::QueueOverflow(QueueOverflowInput {
            seq: None,
            sensor_ns: Some(7),
        })
    );
}

#[test]
fn an_overflow_at_an_unknown_or_damaged_place_is_not_an_input() {
    // Место, которого эта сборка не знает, и место не строкой: очередью камеры это не назвать, порт кадр не выбросит.
    let places = ["\"some_newer_queue\"", "7", "null", "{}", "\"viewfinder_queue\""];
    let body: String = places
        .iter()
        .enumerate()
        .map(|(index, place)| {
            format!(
                "{{\"k\":\"event\",\"t\":5,\"n\":{},\"event\":\"frame_lost\",\"reason\":\"queue_overflow\",\"sensor_ns\":7,\"place\":{place}}}\n",
                index + 1
            )
        })
        .collect();
    let text = format!("{{\"k\":\"header\",\"schema\":3}}\n{body}");

    let JournalInputs::Available {
        lines,
        skipped_by_kind,
        unreadable_lines,
        ..
    } = parse_journal_inputs(&text).unwrap()
    else {
        panic!("ждали входы");
    };

    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(skipped_by_kind["event/frame_lost"], places.len() as u64);
    assert_eq!(unreadable_lines, 0, "строка прочитана, она просто не вход");
}
