//! Записи-входы схемы 3: точные строки действий с привязкой к кадру, настроек, вида, доставки датчиков и потерь, плюс
//! размер записи очереди и классификация «вход или нет». Вынесено из `tests.rs` по смыслу (предел размера модуля).

use super::tests::assert_line;
use super::*;

/// Действие с привязкой к кадру: те же `k` и `action`, что у простого, плюс `after` и (если не по умолчанию) `cause`.
#[test]
fn anchored_actions_keep_their_name_and_add_the_frame_anchor_and_cause() {
    let anchor = FrameAnchor {
        sensor_ns: 1_000,
        seq: Some(7),
        frame_number: Some(9),
    };
    assert_line(
        BaseRecord::AnchoredAction(AnchoredAction::after_frame(
            ActionRecord::ExposureBias { ev: -0.5 },
            anchor,
        )),
        r#"{"t":42,"n":7,"k":"action","action":"exposure_bias","ev":-0.5,"after":{"sensor_ns":1000,"seq":7,"frame_number":9}}"#,
    );
    assert_line(
        BaseRecord::AnchoredAction(AnchoredAction::repeated_at_file_start(
            ActionRecord::Torch {
                mode: TorchModeRecord::On,
            },
            None,
        )),
        r#"{"t":42,"n":7,"k":"action","action":"torch","mode":"on","cause":"journal_file_start"}"#,
    );
    // Привязка без `seq` и номера кадра Camera2: пишется только время сенсора.
    assert_line(
        BaseRecord::AnchoredAction(AnchoredAction::after_frame(
            ActionRecord::PhotoInRecording,
            FrameAnchor {
                sensor_ns: 5,
                seq: None,
                frame_number: None,
            },
        )),
        r#"{"t":42,"n":7,"k":"action","action":"photo_in_recording","after":{"sensor_ns":5}}"#,
    );
}

#[test]
fn lens_intent_has_an_exact_line() {
    assert_line(
        BaseRecord::Action(ActionRecord::LensIntent {
            facing: CameraFacing::Back,
            ratio: 2.5,
            gesture: LensIntentGesture::Discrete,
            standby: None,
        }),
        r#"{"t":42,"n":7,"k":"action","action":"lens_intent","facing":"back","ratio":2.5,"gesture":"discrete"}"#,
    );
    assert_line(
        BaseRecord::Action(ActionRecord::LensIntent {
            facing: CameraFacing::Back,
            ratio: 2.5,
            gesture: LensIntentGesture::Continuous,
            standby: Some(LensStandbyDemand::KeepNeighbourWarm),
        }),
        r#"{"t":42,"n":7,"k":"action","action":"lens_intent","facing":"back","ratio":2.5,"gesture":"continuous","standby":"keep_neighbour_warm"}"#,
    );
}

#[test]
fn white_held_has_an_exact_line_and_is_an_input_but_the_follow_speed_is_not() {
    let held = BaseRecord::AnchoredAction(AnchoredAction::repeated_at_file_start(
        ActionRecord::WhiteHeld {
            source: StaticLabel::new("phone"),
            kelvin: 4300.0,
            duv: 0.5,
        },
        None,
    ));
    assert_eq!(held.input_class(), InputClass::Input(InputKind::WhiteHeld));
    assert_line(
        held,
        r#"{"t":42,"n":7,"k":"action","action":"white_held","source":"phone","kelvin":4300.0,"duv":0.5,"cause":"journal_file_start"}"#,
    );
    // Скорость слежения выбирают только настройки: вход порта — `settings_change`, а не это действие.
    assert_eq!(
        BaseRecord::Action(ActionRecord::WhiteFollowSpeed { speed_ms: 1500 }).input_class(),
        InputClass::NotInput
    );
}

#[test]
fn settings_and_look_records_embed_their_json_payload_without_escaping() {
    let payload = |text: &str| RawJsonPayload::from_json_text(text).unwrap();
    assert_line(
        BaseRecord::SettingsChange(Box::new(SettingsChangeRecord {
            changes: vec![SettingChangeEntry {
                path: "video.fps".to_owned(),
                value: payload(r#"{"x":1.5,"y":[1,2]}"#),
            }],
        })),
        r#"{"t":42,"n":7,"k":"settings_change","changes":[{"path":"video.fps","value":{"x":1.5,"y":[1,2]}}]}"#,
    );
    assert_line(
        BaseRecord::SettingsState(Box::new(SettingsStateRecord {
            settings: payload(r#"{"a":true}"#),
            pinned: vec!["a".to_owned()],
            cause: InputCause::JournalFileStart,
        })),
        r#"{"t":42,"n":7,"k":"settings_state","settings":{"a":true},"pinned":["a"],"cause":"journal_file_start"}"#,
    );
    assert_line(
        BaseRecord::LookRecipe(Box::new(LookRecipeRecord {
            recipe: payload("[1,2]"),
            fingerprint: Some(18_446_744_073_709_551_615),
            cause: InputCause::Command,
        })),
        r#"{"t":42,"n":7,"k":"look_recipe","recipe":[1,2],"fingerprint":18446744073709551615}"#,
    );
    // Без отпечатка поле не пишется.
    assert_line(
        BaseRecord::LookRecipe(Box::new(LookRecipeRecord {
            recipe: payload("{}"),
            fingerprint: None,
            cause: InputCause::Command,
        })),
        r#"{"t":42,"n":7,"k":"look_recipe","recipe":{}}"#,
    );
}

#[test]
fn sensor_delivery_has_an_exact_line_and_omits_what_is_unknown() {
    assert_line(
        BaseRecord::SensorDelivery(SensorDeliveryRecord {
            consumer: SensorConsumer::Stabilizer,
            seq: 12,
            sensor_ns: 12_000,
            gyro_until_ns: Some(11_990),
            gravity_t_ns: None,
            window: SensorWindow::Complete,
        }),
        r#"{"t":42,"n":7,"k":"sensor_delivery","consumer":"stabilizer","seq":12,"sensor_ns":12000,"gyro_until_ns":11990,"window":"complete"}"#,
    );
    assert_line(
        BaseRecord::SensorDelivery(SensorDeliveryRecord {
            consumer: SensorConsumer::Denoise,
            seq: 1,
            sensor_ns: 2,
            gyro_until_ns: None,
            gravity_t_ns: Some(3),
            window: SensorWindow::Empty,
        }),
        r#"{"t":42,"n":7,"k":"sensor_delivery","consumer":"denoise","seq":1,"sensor_ns":2,"gravity_t_ns":3,"window":"empty"}"#,
    );
}

#[test]
fn a_loss_event_names_the_numbers_and_frames_it_lost() {
    assert_line(
        QueuedRecord::journal_event(JournalOwnEvent::JournalRecordsLost {
            count: 5,
            lane: LossLane::Stabilization,
            detail: Box::new(LostRecordsDetail {
                first_n: Some(10),
                last_n: Some(20),
                first_frame: Some(FrameKey { seq: 3, sensor_ns: 300 }),
                last_frame: Some(FrameKey { seq: 7, sensor_ns: 700 }),
                without_frame_key: 2,
            }),
        }),
        r#"{"t":42,"n":7,"k":"event","event":"journal_records_lost","count":5,"lane":"stabilization","first_n":10,"last_n":20,"first_frame":{"seq":3,"sensor_ns":300},"last_frame":{"seq":7,"sensor_ns":700},"without_frame_key":2}"#,
    );
}

/// Пустой JSON-фрагмент и несколько значений в одном тексте — отказ, а не битая строка в журнале.
#[test]
fn raw_json_payload_refuses_text_that_is_not_one_json_value() {
    assert!(RawJsonPayload::from_json_text("").is_err());
    assert!(RawJsonPayload::from_json_text("1 2").is_err());
    assert!(RawJsonPayload::from_json_text("{").is_err());
    assert_eq!(RawJsonPayload::from_json_text("  [1]  ").unwrap().as_json_text(), "[1]");
    let from_value = RawJsonPayload::from_serializable(&serde_json::json!({"k": 1})).unwrap();
    assert_eq!(from_value.as_json_text(), r#"{"k":1}"#);
}

/// Запись очереди с новыми видами не выросла: тяжёлая JSON-нагрузка лежит в куче за указателем.
#[test]
fn the_base_queue_record_did_not_grow_with_the_new_input_kinds() {
    assert_eq!(std::mem::size_of::<QueuedRecord>(), 96);
    assert_eq!(std::mem::size_of::<BaseRecord>(), 96);
}

/// Очередь: запись основы классифицирует сама основа, а записи слоёв и события журнала — не входы.
#[test]
fn the_queue_classifies_base_records_by_kind_and_never_calls_layer_or_journal_records_inputs() {
    let intent: QueuedRecord = BaseRecord::Action(ActionRecord::ExposureBias { ev: 1.0 }).into();
    assert_eq!(intent.input_class(), InputClass::Input(InputKind::ExposureBias));
    let applied_zoom: QueuedRecord = BaseRecord::Action(ActionRecord::Zoom { ratio: 2.0 }).into();
    assert_eq!(applied_zoom.input_class(), InputClass::NotInput);

    let layer_record: QueuedRecord = StabConfigRecord {
        instance: 1,
        reason: StabConfigReason::Created,
        algorithm_version: 1,
        mode: StabMode::Action,
        look_ahead_frames: 1,
        latency_budget_ns: 1,
        spec: StabSpecJson::from_serializable(&serde_json::json!({})).unwrap(),
    }
    .into();
    assert_eq!(layer_record.input_class(), InputClass::NotInput);
    let own_event = QueuedRecord::journal_event(JournalOwnEvent::Panic {
        thread: "t".to_owned(),
        message: "m".to_owned(),
    });
    assert_eq!(own_event.input_class(), InputClass::NotInput);
}
