#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Перечень входов и разметка «вход или нет» (E133): полнота, уникальность имён и совпадение с тем, что пишется в строку.

mod common;

use std::collections::BTreeSet;

use common::inputs::{anchored_action_example, input_example};
use frame_journal::record::{
    ActionRecord, BaseRecord, CameraFacing, EventRecord, FlickerProtectionMode, InputCause, InputClass, InputKind,
    LensIntentGesture, StaticLabel, TorchModeRecord, WhiteResumeRuleRecord,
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
        InputKind::RecordStart => 5,
        InputKind::RecordPause => 6,
        InputKind::RecordResume => 7,
        InputKind::RecordStop => 8,
        InputKind::PhotoInRecording => 9,
        InputKind::MeteringPoint => 10,
        InputKind::MeteringPointReset => 11,
        InputKind::ExposureBias => 12,
        InputKind::ManualExposure => 13,
        InputKind::WhiteTake => 14,
        InputKind::WhiteFollow => 15,
        InputKind::WhiteFollowPause => 16,
        InputKind::WhiteManual => 17,
        InputKind::WhiteHeld => 18,
        InputKind::WhiteAdjust => 19,
        InputKind::Torch => 20,
        InputKind::LensIntent => 21,
        InputKind::ExposureTrackingPause => 22,
        InputKind::SettingsChange => 23,
        InputKind::SettingsState => 24,
        InputKind::LookRecipe => 25,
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
    assert_eq!(position_of(InputKind::LookRecipe) + 1, InputKind::ALL.len());
}

#[test]
fn wire_names_are_unique_and_found_back_by_from_wire() {
    let mut seen = BTreeSet::new();
    for kind in InputKind::ALL {
        let name = kind.wire_name();
        assert!(seen.insert(name), "имя {name:?} занято двумя видами");
        assert_eq!(InputKind::from_wire(name.kind, name.subkind), Some(kind));
    }
    assert_eq!(InputKind::from_wire("video_step", None), None, "не вход");
    assert_eq!(
        InputKind::from_wire("action", Some("zoom")),
        None,
        "применённый зум — решение"
    );
    assert_eq!(InputKind::from_wire("event", Some("frame_lost")), None);
}

/// Что реально пишется в строку: `(k, подвид)`.
fn written_name(record: &BaseRecord) -> (String, Option<String>) {
    let value: Value = serde_json::to_value(record).unwrap();
    let kind = value["k"].as_str().unwrap().to_owned();
    let subkind = match kind.as_str() {
        "action" => value["action"].as_str().map(str::to_owned),
        "event" => value["event"].as_str().map(str::to_owned),
        _ => None,
    };
    (kind, subkind)
}

#[test]
fn every_input_example_is_classified_as_its_own_kind_and_written_under_its_wire_name() {
    for kind in InputKind::ALL {
        let (record, _) = input_example(kind);
        assert_eq!(record.input_class(), InputClass::Input(kind), "{kind:?}");
        let name = kind.wire_name();
        assert_eq!(
            written_name(&record),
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
                written_name(&record),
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
