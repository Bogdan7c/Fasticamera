//! Примеры записей-входов: по одному на каждый вид `InputKind` и то, во что их должен прочитать читатель входов.
//!
//! Функции — исчерпывающие `match` без `_ =>`: новый вид входа не соберётся в тестах, пока для него не написан пример.

use frame_journal::input_reader::JournalInput;
use frame_journal::record::{
    ActionRecord, AnchoredAction, AnswersTakenRecord, BaseRecord, BatteryCurrentRecord, CameraFacing, CameraFrameInput,
    ChargingState, CurrentSignConvention, EventRecord, ExposureBiasInput, ExposureTrackingPauseInput,
    ExposureTrackingPauseRecord, FollowPause, FrameAnchor, InputAction, InputCause, InputContext, InputKind,
    LensIntentGesture, LensIntentInput, LensStandbyDemand, LockState, LookRecipeInput, LookRecipeRecord,
    ManualExposureInput, ManualValue, MetaState, MeteringPointInput, NoFields, PowerSampleRecord, PowerSource,
    RawJsonPayload, RecordBoundary, SensorConsumer, SensorDeliveryRecord, SensorWindow, SettingChangeEntry,
    SettingChangeInput, SettingsChangeInput, SettingsChangeRecord, SettingsStateInput, SettingsStateRecord,
    StaticLabel, ThermalChangedInput, ThermalLevel, TorchInput, TorchModeRecord, TransitionKind, WhiteAdjustInput,
    WhiteAxis, WhiteExchangeRecord, WhiteFollowInput, WhiteFollowPauseInput, WhiteHeldInput, WhiteManualInput,
    WhiteTakeInput,
};
use frame_journal::record::{CameraFrameRecord, FrameKey, FrameLostReason, NormalizedRect, QueueOverflowInput};
use frame_journal::record::{ScreenColorInput, ScreenColorRecord, ScreenColorSpace};
use serde_json::json;

/// Привязка к кадру, которой помечены примеры действий с привязкой.
pub fn example_anchor() -> FrameAnchor {
    FrameAnchor {
        sensor_ns: 1_000,
        seq: Some(7),
        frame_number: Some(9),
    }
}

/// Контекст, который читатель должен вернуть для действия с этой привязкой и причиной.
pub fn context_of(after: Option<FrameAnchor>, cause: InputCause) -> InputContext {
    InputContext { after, cause }
}

/// Прямоугольник точки замера в примерах.
const EXAMPLE_RECT: NormalizedRect = [0.25, 0.5, 0.125, 0.0625];

/// Пример действия-входа и то, как его читает читатель при заданном контексте. `None` — вид не действие.
pub type ActionExample = (ActionRecord, Box<dyn Fn(InputContext) -> JournalInput>);

pub fn action_example(kind: InputKind) -> Option<ActionExample> {
    let example: ActionExample = match kind {
        InputKind::RecordStart => (
            ActionRecord::RecordStart { boundary_ns: Some(5) },
            Box::new(|context| {
                JournalInput::RecordStart(InputAction {
                    context,
                    body: RecordBoundary { boundary_ns: Some(5) },
                })
            }),
        ),
        InputKind::RecordPause => (
            ActionRecord::RecordPause { boundary_ns: None },
            Box::new(|context| {
                JournalInput::RecordPause(InputAction {
                    context,
                    body: RecordBoundary { boundary_ns: None },
                })
            }),
        ),
        InputKind::RecordResume => (
            ActionRecord::RecordResume { boundary_ns: Some(6) },
            Box::new(|context| {
                JournalInput::RecordResume(InputAction {
                    context,
                    body: RecordBoundary { boundary_ns: Some(6) },
                })
            }),
        ),
        InputKind::RecordStop => (
            ActionRecord::RecordStop { boundary_ns: Some(7) },
            Box::new(|context| {
                JournalInput::RecordStop(InputAction {
                    context,
                    body: RecordBoundary { boundary_ns: Some(7) },
                })
            }),
        ),
        InputKind::PhotoInRecording => (
            ActionRecord::PhotoInRecording,
            Box::new(|context| {
                JournalInput::PhotoInRecording(InputAction {
                    context,
                    body: NoFields {},
                })
            }),
        ),
        InputKind::MeteringPoint => (
            ActionRecord::MeteringPoint {
                request: 11,
                rect: EXAMPLE_RECT,
                lock: LockState::Locked,
            },
            Box::new(|context| {
                JournalInput::MeteringPoint(InputAction {
                    context,
                    body: MeteringPointInput {
                        request: 11,
                        rect: EXAMPLE_RECT,
                        lock: LockState::Locked,
                    },
                })
            }),
        ),
        InputKind::MeteringPointReset => (
            ActionRecord::MeteringPointReset,
            Box::new(|context| {
                JournalInput::MeteringPointReset(InputAction {
                    context,
                    body: NoFields {},
                })
            }),
        ),
        InputKind::ExposureBias => (
            ActionRecord::ExposureBias { ev: -0.5 },
            Box::new(|context| {
                JournalInput::ExposureBias(InputAction {
                    context,
                    body: ExposureBiasInput { ev: -0.5 },
                })
            }),
        ),
        InputKind::ManualExposure => (
            ActionRecord::ManualExposure {
                iso: ManualValue::Manual(400),
                shutter_ns: ManualValue::Auto,
                focus: Some(ManualValue::Manual(0.25)),
            },
            Box::new(|context| {
                JournalInput::ManualExposure(InputAction {
                    context,
                    body: ManualExposureInput {
                        iso: ManualValue::Manual(400),
                        shutter_ns: ManualValue::Auto,
                        focus: Some(ManualValue::Manual(0.25)),
                    },
                })
            }),
        ),
        InputKind::WhiteTake => (
            ActionRecord::WhiteTake {
                source: StaticLabel::new("phone"),
                transition: TransitionKind::Over { duration_ms: 300 },
            },
            Box::new(|context| {
                JournalInput::WhiteTake(InputAction {
                    context,
                    body: WhiteTakeInput {
                        source: "phone".to_owned(),
                        transition: TransitionKind::Over { duration_ms: 300 },
                    },
                })
            }),
        ),
        InputKind::WhiteFollow => (
            ActionRecord::WhiteFollow {
                source: StaticLabel::new("phone"),
            },
            Box::new(|context| {
                JournalInput::WhiteFollow(InputAction {
                    context,
                    body: WhiteFollowInput {
                        source: "phone".to_owned(),
                    },
                })
            }),
        ),
        InputKind::WhiteHeld => (
            ActionRecord::WhiteHeld {
                source: StaticLabel::new("phone"),
                kelvin: 4300.0,
                duv: 0.5,
            },
            Box::new(|context| {
                JournalInput::WhiteHeld(InputAction {
                    context,
                    body: WhiteHeldInput {
                        source: "phone".to_owned(),
                        kelvin: 4300.0,
                        duv: 0.5,
                    },
                })
            }),
        ),
        InputKind::WhiteFollowPause => (
            ActionRecord::WhiteFollowPause {
                pause: FollowPause::Paused,
            },
            Box::new(|context| {
                JournalInput::WhiteFollowPause(InputAction {
                    context,
                    body: WhiteFollowPauseInput {
                        pause: FollowPause::Paused,
                    },
                })
            }),
        ),
        InputKind::WhiteManual => (
            ActionRecord::WhiteManual {
                kelvin: 5600.0,
                duv: -0.5,
                transition: TransitionKind::Immediate,
            },
            Box::new(|context| {
                JournalInput::WhiteManual(InputAction {
                    context,
                    body: WhiteManualInput {
                        kelvin: 5600.0,
                        duv: -0.5,
                        transition: TransitionKind::Immediate,
                    },
                })
            }),
        ),
        InputKind::WhiteAdjust => (
            ActionRecord::WhiteAdjust {
                axis: WhiteAxis::Tint,
                value: 0.25,
                transition: TransitionKind::Immediate,
            },
            Box::new(|context| {
                JournalInput::WhiteAdjust(InputAction {
                    context,
                    body: WhiteAdjustInput {
                        axis: WhiteAxis::Tint,
                        value: 0.25,
                        transition: TransitionKind::Immediate,
                    },
                })
            }),
        ),
        InputKind::Torch => (
            ActionRecord::Torch {
                mode: TorchModeRecord::Auto,
            },
            Box::new(|context| {
                JournalInput::Torch(InputAction {
                    context,
                    body: TorchInput {
                        mode: TorchModeRecord::Auto,
                    },
                })
            }),
        ),
        InputKind::LensIntent => (
            ActionRecord::LensIntent {
                facing: CameraFacing::Back,
                ratio: 2.5,
                gesture: LensIntentGesture::Continuous,
                standby: Some(LensStandbyDemand::KeepNeighbourWarm),
            },
            Box::new(|context| {
                JournalInput::LensIntent(InputAction {
                    context,
                    body: LensIntentInput {
                        facing: CameraFacing::Back,
                        ratio: 2.5,
                        gesture: LensIntentGesture::Continuous,
                        standby: Some(LensStandbyDemand::KeepNeighbourWarm),
                    },
                })
            }),
        ),
        InputKind::ExposureTrackingPause => (
            ActionRecord::ExposureTrackingPause {
                pause: ExposureTrackingPauseRecord::Paused,
            },
            Box::new(|context| {
                JournalInput::ExposureTrackingPause(InputAction {
                    context,
                    body: ExposureTrackingPauseInput {
                        pause: ExposureTrackingPauseRecord::Paused,
                    },
                })
            }),
        ),
        InputKind::CameraFrame
        | InputKind::PowerSample
        | InputKind::BatteryCurrent
        | InputKind::ThermalChanged
        | InputKind::SensorDelivery
        | InputKind::AnswersTaken
        | InputKind::WhiteExchange
        | InputKind::QueueOverflow
        | InputKind::ScreenColor
        | InputKind::SettingsChange
        | InputKind::SettingsState
        | InputKind::LookRecipe => return None,
    };
    Some(example)
}

/// Пример записи-входа вида `kind` и то, во что её должен прочитать читатель. Действия пишутся простым
/// `BaseRecord::Action` (без привязки и с причиной по умолчанию).
pub fn input_example(kind: InputKind) -> (BaseRecord, JournalInput) {
    if let Some((action, expected)) = action_example(kind) {
        return (BaseRecord::Action(action), expected(InputContext::default()));
    }
    match kind {
        InputKind::CameraFrame => (
            BaseRecord::CameraFrame(CameraFrameRecord {
                seq: 3,
                sensor_ns: 3_000,
                frame_number: Some(30),
                exposure_ns: Some(8_000_000),
                iso: Some(100),
                frame_duration_ns: Some(16_666_666),
                meta: MetaState::Missing,
                missing_reason: Some(StaticLabel::new("no_result")),
            }),
            JournalInput::CameraFrame(CameraFrameInput {
                seq: 3,
                sensor_ns: 3_000,
                frame_number: Some(30),
                exposure_ns: Some(8_000_000),
                iso: Some(100),
                frame_duration_ns: Some(16_666_666),
                meta: MetaState::Missing,
                missing_reason: Some("no_result".to_owned()),
            }),
        ),
        InputKind::PowerSample => {
            let sample = PowerSampleRecord {
                thermal_status: ThermalLevel::Moderate,
                headroom: Some(0.5),
                battery_temp_dc: Some(312),
                charging: ChargingState::Discharging,
                power_source: PowerSource::Unplugged,
                battery_level_pct: Some(80),
            };
            (BaseRecord::PowerSample(sample), JournalInput::PowerSample(sample))
        }
        InputKind::BatteryCurrent => {
            let current = BatteryCurrentRecord {
                current_ua: Some(-1_250_000),
                discharge_sign: Some(CurrentSignConvention::NegativeWhenDischarging),
                voltage_mv: Some(4_050),
                battery_temp_dc: Some(305),
                charging: ChargingState::Discharging,
                power_source: PowerSource::Unplugged,
            };
            (
                BaseRecord::BatteryCurrent(current),
                JournalInput::BatteryCurrent(current),
            )
        }
        InputKind::ThermalChanged => (
            BaseRecord::Event(EventRecord::ThermalChanged {
                from: ThermalLevel::Light,
                to: ThermalLevel::Severe,
            }),
            JournalInput::ThermalChanged(ThermalChangedInput {
                from: ThermalLevel::Light,
                to: ThermalLevel::Severe,
            }),
        ),
        InputKind::SensorDelivery => {
            let delivery = SensorDeliveryRecord {
                consumer: SensorConsumer::Denoise,
                seq: 12,
                sensor_ns: 12_000,
                gyro_until_ns: Some(11_990),
                gravity_t_ns: None,
                window: SensorWindow::Truncated,
            };
            (
                BaseRecord::SensorDelivery(delivery),
                JournalInput::SensorDelivery(delivery),
            )
        }
        InputKind::AnswersTaken => {
            let answers = AnswersTakenRecord {
                source: FrameKey {
                    seq: 41,
                    sensor_ns: 1_000,
                },
                taken_on: FrameKey {
                    seq: 42,
                    sensor_ns: 2_000,
                },
            };
            (BaseRecord::AnswersTaken(answers), JournalInput::AnswersTaken(answers))
        }
        InputKind::WhiteExchange => {
            let exchange = WhiteExchangeRecord {
                answered_on: FrameKey {
                    seq: 45,
                    sensor_ns: 5_000,
                },
                seen_on: FrameKey {
                    seq: 46,
                    sensor_ns: 6_000,
                },
            };
            (
                BaseRecord::WhiteExchange(exchange),
                JournalInput::WhiteExchange(exchange),
            )
        }
        InputKind::ScreenColor => (
            BaseRecord::ScreenColor(ScreenColorRecord {
                seq: 44,
                sensor_ns: 4_000,
                color_space: ScreenColorSpace::DisplayP3,
                cause: InputCause::Command,
            }),
            JournalInput::ScreenColor(ScreenColorInput {
                seq: 44,
                sensor_ns: 4_000,
                color_space: "display_p3".to_owned(),
                cause: InputCause::Command,
            }),
        ),
        InputKind::QueueOverflow => (
            BaseRecord::Event(EventRecord::FrameLost {
                reason: FrameLostReason::QueueOverflow,
                seq: Some(43),
                sensor_ns: Some(3_000),
                pts_ns: None,
                lost_frames: None,
                frame_number: None,
                place: None,
            }),
            JournalInput::QueueOverflow(QueueOverflowInput {
                seq: Some(43),
                sensor_ns: Some(3_000),
            }),
        ),
        InputKind::SettingsChange => (
            BaseRecord::SettingsChange(Box::new(SettingsChangeRecord {
                changes: vec![
                    SettingChangeEntry {
                        path: "video.stabilization".to_owned(),
                        value: RawJsonPayload::from_json_text(r#""high""#).unwrap(),
                    },
                    SettingChangeEntry {
                        path: "metering.period".to_owned(),
                        value: RawJsonPayload::from_json_text("4").unwrap(),
                    },
                ],
            })),
            JournalInput::SettingsChange(SettingsChangeInput {
                changes: vec![
                    SettingChangeInput {
                        path: "video.stabilization".to_owned(),
                        value: json!("high"),
                    },
                    SettingChangeInput {
                        path: "metering.period".to_owned(),
                        value: json!(4),
                    },
                ],
            }),
        ),
        InputKind::SettingsState => (
            BaseRecord::SettingsState(Box::new(SettingsStateRecord {
                settings: RawJsonPayload::from_json_text(r#"{"video":{"fps":60},"white":{"keep":true}}"#).unwrap(),
                pinned: vec!["video.fps".to_owned()],
                cause: InputCause::JournalFileStart,
            })),
            JournalInput::SettingsState(SettingsStateInput {
                settings: json!({"video": {"fps": 60}, "white": {"keep": true}}),
                pinned: vec!["video.fps".to_owned()],
                cause: InputCause::JournalFileStart,
            }),
        ),
        InputKind::LookRecipe => (
            BaseRecord::LookRecipe(Box::new(LookRecipeRecord {
                recipe: RawJsonPayload::from_json_text(r#"{"tone":"filmic","contrast":0.25}"#).unwrap(),
                fingerprint: Some(0xDEAD_BEEF),
                cause: InputCause::Command,
            })),
            JournalInput::LookRecipe(LookRecipeInput {
                recipe: json!({"tone": "filmic", "contrast": 0.25}),
                fingerprint: Some(0xDEAD_BEEF),
                cause: InputCause::Command,
            }),
        ),
        InputKind::RecordStart
        | InputKind::RecordPause
        | InputKind::RecordResume
        | InputKind::RecordStop
        | InputKind::PhotoInRecording
        | InputKind::MeteringPoint
        | InputKind::MeteringPointReset
        | InputKind::ExposureBias
        | InputKind::ManualExposure
        | InputKind::WhiteTake
        | InputKind::WhiteFollow
        | InputKind::WhiteHeld
        | InputKind::WhiteFollowPause
        | InputKind::WhiteManual
        | InputKind::WhiteAdjust
        | InputKind::Torch
        | InputKind::LensIntent
        | InputKind::ExposureTrackingPause => unreachable!("действия разобраны выше"),
    }
}

/// То же действие с привязкой к кадру и причиной: запись `BaseRecord::AnchoredAction`.
pub fn anchored_action_example(kind: InputKind, cause: InputCause) -> Option<(BaseRecord, JournalInput)> {
    let (action, expected) = action_example(kind)?;
    let anchor = example_anchor();
    let record = match cause {
        InputCause::Command => AnchoredAction::after_frame(action, anchor),
        InputCause::JournalFileStart => AnchoredAction::repeated_at_file_start(action, Some(anchor)),
    };
    Some((
        BaseRecord::AnchoredAction(record),
        expected(context_of(Some(anchor), cause)),
    ))
}
