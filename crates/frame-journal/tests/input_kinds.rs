#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Перечень входов и разметка «вход или нет» (E133): полнота, уникальность имён и совпадение с тем, что пишется в строку.

mod common;

use std::collections::BTreeSet;

use common::inputs::{anchored_action_example, input_example};
use frame_journal::record::{
    ActionRecord, AlignmentFate, AnswerFateRecord, BaseRecord, CameraFacing, EventRecord, FlickerProtectionMode,
    FrameKey, FrameLostReason, FrameSkipReason, GpuTimeFate, InputCause, InputClass, InputKind, InputWireName,
    LensIntentGesture, LossPlaceField, MeteringFate, ShadowsFate, StaticLabel, TorchModeRecord, WhiteResumeRuleRecord,
};
use serde_json::Value;

/// Порядковый номер вида: исчерпывающий `match` — новый вид не соберётся, пока его не добавят сюда (и в `ALL`).
fn position_of(kind: InputKind) -> usize {
    match kind {
        InputKind::CameraFrame => 0,
        InputKind::PowerSample => 1,
        InputKind::BatteryCurrent => 2,
        InputKind::ThermalChanged => 3,
        InputKind::SensorDelivery => 4,
        InputKind::AnswersTaken => 5,
        InputKind::WhiteExchange => 6,
        InputKind::QueueOverflow => 7,
        InputKind::RecordStart => 8,
        InputKind::RecordPause => 9,
        InputKind::RecordResume => 10,
        InputKind::RecordStop => 11,
        InputKind::PhotoInRecording => 12,
        InputKind::MeteringPoint => 13,
        InputKind::MeteringPointReset => 14,
        InputKind::ExposureBias => 15,
        InputKind::ManualExposure => 16,
        InputKind::WhiteTake => 17,
        InputKind::WhiteFollow => 18,
        InputKind::WhiteFollowPause => 19,
        InputKind::WhiteManual => 20,
        InputKind::WhiteHeld => 21,
        InputKind::WhiteAdjust => 22,
        InputKind::Torch => 23,
        InputKind::LensIntent => 24,
        InputKind::ExposureTrackingPause => 25,
        InputKind::SettingsChange => 26,
        InputKind::SettingsState => 27,
        InputKind::LookRecipe => 28,
        InputKind::ScreenColor => 29,
    }
}

#[test]
fn every_input_kind_is_listed_exactly_once() {
    let positions: Vec<usize> = InputKind::ALL.iter().map(|kind| position_of(*kind)).collect();
    let expected: Vec<usize> = (0..InputKind::ALL.len()).collect();
    assert_eq!(
        positions, expected,
        "ALL перечисляет каждый вид один раз и в порядке объявления"
    );
    // Номера идут без пропусков до последнего варианта: вид, добавленный в `position_of`, но не в `ALL`, ломает счёт.
    assert_eq!(position_of(InputKind::ScreenColor) + 1, InputKind::ALL.len());
}

#[test]
fn wire_names_are_unique_and_found_back_by_from_wire() {
    let found = |kind, subkind, reason| InputKind::from_wire(kind, subkind, reason, LossPlaceField::Absent);
    let mut seen = BTreeSet::new();
    for kind in InputKind::ALL {
        let name = kind.wire_name();
        assert!(seen.insert(name), "имя {name:?} занято двумя видами");
        assert_eq!(found(name.kind, name.subkind, name.reason), Some(kind));
    }
    assert_eq!(found("video_step", None, None), None, "не вход");
    assert_eq!(found("answer_fate", None, None), None, "судьба ответа — решение");
    assert_eq!(found("action", Some("zoom"), None), None, "применённый зум — решение");
    assert_eq!(found("event", Some("frame_lost"), None), None);
    assert_eq!(
        found("event", Some("frame_lost"), Some("encoder_busy")),
        None,
        "из потерь вход только переполнение очереди"
    );
    assert_eq!(
        found("event", Some("frame_lost"), Some("queue_overflow")),
        Some(InputKind::QueueOverflow)
    );
    assert_eq!(
        InputKind::from_wire(
            "event",
            Some("frame_lost"),
            Some("queue_overflow"),
            LossPlaceField::Present
        ),
        None,
        "переполнение в названном месте — не очередь камеры"
    );
}

/// Что реально пишется в строку: `(k, подвид)` и причина, если она входит в имя вида.
fn written_name(record: &BaseRecord, expected: InputWireName) -> (String, Option<String>) {
    let value: Value = serde_json::to_value(record).unwrap();
    let kind = value["k"].as_str().unwrap().to_owned();
    let subkind = match kind.as_str() {
        "action" => value["action"].as_str().map(str::to_owned),
        "event" => value["event"].as_str().map(str::to_owned),
        _ => None,
    };
    if let Some(reason) = expected.reason {
        assert_eq!(value["reason"], reason, "причина входит в имя вида: {value}");
    }
    (kind, subkind)
}

#[test]
fn every_input_example_is_classified_as_its_own_kind_and_written_under_its_wire_name() {
    for kind in InputKind::ALL {
        let (record, _) = input_example(kind);
        assert_eq!(record.input_class(), InputClass::Input(kind), "{kind:?}");
        let name = kind.wire_name();
        assert_eq!(
            written_name(&record, name),
            (name.kind.to_owned(), name.subkind.map(str::to_owned)),
            "{kind:?}: имя в строке не совпало с `wire_name`"
        );
    }
}

#[test]
fn an_action_with_a_frame_anchor_is_the_same_input_under_the_same_name() {
    for kind in InputKind::ALL {
        for cause in [InputCause::Command, InputCause::JournalFileStart] {
            let Some((record, _)) = anchored_action_example(kind, cause) else {
                continue;
            };
            assert_eq!(record.input_class(), InputClass::Input(kind), "{kind:?}");
            let name = kind.wire_name();
            assert_eq!(
                written_name(&record, name),
                (name.kind.to_owned(), name.subkind.map(str::to_owned)),
                "{kind:?}"
            );
        }
    }
}

#[test]
fn decisions_and_settings_consequences_are_not_inputs() {
    let not_inputs: Vec<BaseRecord> = vec![
        BaseRecord::Action(ActionRecord::Zoom { ratio: 2.0 }),
        BaseRecord::Action(ActionRecord::LensSwitched {
            camera: StaticLabel::new("tele"),
        }),
        BaseRecord::Action(ActionRecord::CameraStreamInactive),
        BaseRecord::Action(ActionRecord::CameraStreamRestart),
        BaseRecord::Action(ActionRecord::FirstLiveFrame {
            facing: CameraFacing::Back,
        }),
        BaseRecord::Action(ActionRecord::TorchAutoLatched { lit: true }),
        // Эти три приходят из слоя настроек приложения: входом будет `settings_change`/`settings_state`.
        BaseRecord::Action(ActionRecord::FlickerProtection {
            mode: FlickerProtectionMode::Mains50Hz,
        }),
        BaseRecord::Action(ActionRecord::MeteringPeriod { frames: 4 }),
        BaseRecord::Action(ActionRecord::WhiteFollowSpeed { speed_ms: 1500 }),
        BaseRecord::Action(ActionRecord::WhiteResumeRule {
            rule: WhiteResumeRuleRecord::KeepLast,
        }),
        BaseRecord::Event(EventRecord::EncoderLost),
        BaseRecord::Event(EventRecord::FrameSkipped {
            seq: 1,
            sensor_ns: 2,
            reason: FrameSkipReason::Superseded,
        }),
        BaseRecord::Event(EventRecord::FrameLost {
            reason: FrameLostReason::RenderNotLive,
            seq: Some(1),
            sensor_ns: Some(2),
            pts_ns: None,
            lost_frames: None,
            frame_number: None,
            place: None,
        }),
        BaseRecord::AnswerFate(AnswerFateRecord {
            source: FrameKey { seq: 1, sensor_ns: 2 },
            metering: MeteringFate::Submitted,
            alignment: AlignmentFate::Accepted,
            shadows: ShadowsFate::Accepted,
            gpu_time: GpuTimeFate::Accepted,
        }),
        BaseRecord::Event(EventRecord::StreamDegraded { reason: None }),
        BaseRecord::Event(EventRecord::AutoStop {
            reason: StaticLabel::new("thermal"),
        }),
    ];
    for record in &not_inputs {
        assert_eq!(record.input_class(), InputClass::NotInput, "{record:?}");
    }
    for record in common::one_of_each_kind(1) {
        // Из «по одной записи каждого вида основы» входом бывает только приход кадра (`camera_frame`).
        let expected = match record {
            BaseRecord::CameraFrame(_) => InputClass::Input(InputKind::CameraFrame),
            _ => InputClass::NotInput,
        };
        assert_eq!(record.input_class(), expected, "{record:?}");
    }
    // Различие намерения и результата: намерение объектива — вход, применённое значение — нет.
    let intent = BaseRecord::Action(ActionRecord::LensIntent {
        facing: CameraFacing::Front,
        ratio: 1.0,
        gesture: LensIntentGesture::Discrete,
        standby: None,
    });
    assert_eq!(intent.input_class(), InputClass::Input(InputKind::LensIntent));
    let torch = BaseRecord::Action(ActionRecord::Torch {
        mode: TorchModeRecord::On,
    });
    assert_eq!(torch.input_class(), InputClass::Input(InputKind::Torch));
}
