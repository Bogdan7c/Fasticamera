//! Входы человека в журнале движка (sim-05, E133, E135, E136): каждая команда размечена, действие человека несёт кадр,
//! который движок обработал последним, намерение объектива пишется «как получено», а состояние в силе повторяется в
//! начале каждого нового файла при ВЫКЛЮЧЕННЫХ слоях. Стенд — настоящий журнал во временном каталоге; входы читаются
//! тем же читателем, который получит порт (`parse_journal_inputs`), поэтому проверяется то, что порт реально увидит.

use std::path::Path;

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso, ManualControl, OpticalStabilizationControl};
use camera_contract::flash::{VideoRecordingActivity, VideoTorchMode};
use camera_contract::ids::LensFacing;
use camera_contract::three_a::{
    FlickerProtectionSetting, LowLightPriority, MainsFrequency, MotionShutterCap, ThreeAProfile, VideoAutoLowLightFps,
};
use camera_contract::white::{WhiteSourceId, WhiteTransition};
use camera_contract::zoom::{LensIntent, StandbyDemand, StandbyPolicy, VideoLensLockPolicy, ZoomGesture, ZoomRatio};
use frame_journal::input_reader::{InputLine, JournalInput, JournalInputs, parse_journal_inputs};
use frame_journal::record::{
    CameraFacing, ExposureTrackingPauseRecord, FollowPause, FrameAnchor, InputCause, LensIntentGesture,
    LensStandbyDemand, LockState, ManualValue, TorchModeRecord,
};

use super::lens_support::LensRig;
use super::three_a_support::center;
use super::white_support::setting;
use super::*;
use crate::journal_test_support::{JournalProbe, started_path};
use crate::streaming_pause::StreamingPause;
use crate::white::{WhiteFollowPause, WhiteResumeRule};

/// Входы файла журнала в том виде, в каком их получает порт. Файл читается после `probe.finish`.
fn inputs_of(path: &Path) -> Vec<InputLine> {
    let text = std::fs::read_to_string(path).expect("файл журнала читается");
    match parse_journal_inputs(&text).expect("журнал читается читателем входов") {
        JournalInputs::Available { lines, .. } => lines,
        JournalInputs::PredatesInputs { schema } => panic!("журнал схемы {schema} без входов"),
    }
}

/// Кадр, который движок обработал последним, как ключ входа. Берётся из статуса движка, а не из журнала.
fn last_processed_frame(lens: &LensRig) -> FrameAnchor {
    let last = lens
        .rig
        .engine
        .status()
        .three_a
        .last_result
        .expect("движок обработал хотя бы один кадр");
    FrameAnchor {
        sensor_ns: last
            .sensor_timestamp
            .map(SensorTimestamp::as_nanos)
            .expect("метка сенсора"),
        seq: None,
        frame_number: Some(last.frame_number.0),
    }
}

fn bias(ev: f32) -> ExposureBias {
    ExposureBias::from_ev(ev).expect("EV")
}

/// Одна запись входа: действие с контекстом (кадр и причина).
fn exposure_biases(lines: &[InputLine]) -> Vec<(Option<FrameAnchor>, InputCause, f32)> {
    lines
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::ExposureBias(action) => Some((action.context.after, action.context.cause, action.body.ev)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_human_command_is_written_after_the_last_frame_the_engine_processed_and_not_an_earlier_one() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());

    let first_frame = last_processed_frame(&lens);
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposureBias { bias: bias(1.0) }),
        CommandOutcome::Accepted
    );
    lens.frames(2);
    let later_frame = last_processed_frame(&lens);
    assert_ne!(first_frame, later_frame, "между командами прошли кадры");
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposureBias { bias: bias(-1.0) }),
        CommandOutcome::Accepted
    );
    probe.finish(&path);

    let written = exposure_biases(&inputs_of(&path));
    assert_eq!(
        written,
        vec![
            (Some(first_frame), InputCause::Command, 1.0),
            (Some(later_frame), InputCause::Command, -1.0),
        ],
        "каждая команда стоит после кадра, обработанного к её приёму"
    );
}

#[test]
fn a_command_before_any_frame_is_written_without_a_frame_key() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::closed_with_journal(probe.sink());
    lens.rig.send(CameraCommand::Open { target: wide() });
    lens.rig.send(CameraCommand::Configure {
        mode: mode_raw10_4x3_at(60),
    });
    lens.rig.send(CameraCommand::StartStreaming {
        intent: CaptureIntent::Preview,
    });
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposureBias { bias: bias(0.5) }),
        CommandOutcome::Accepted
    );
    probe.finish(&path);

    assert_eq!(
        exposure_biases(&inputs_of(&path)),
        vec![(None, InputCause::Command, 0.5)],
        "кадров не было — ключа нет, но вход записан"
    );
}

#[test]
fn settings_consequences_and_lifecycle_commands_write_no_input() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());

    // Следствия настроек: приёмники `SettingsRuntime`. Каждая команда обязана быть принята, иначе тест ничего не значит.
    let settings_consequences = [
        CameraCommand::SetFlickerProtection {
            setting: FlickerProtectionSetting::Protect(MainsFrequency::Hz60),
        },
        CameraCommand::SetWhiteResumeRule {
            rule: WhiteResumeRule::KeepLast,
        },
        CameraCommand::SetLowLightPriority {
            priority: LowLightPriority::ShutterFirst,
        },
        CameraCommand::SetPhotoAutoMaxShutter {
            max_shutter: ExposureTime::new(Duration::from_millis(100)).expect("выдержка"),
        },
        CameraCommand::SetVideoAutoLowLightFps {
            setting: VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 },
        },
        CameraCommand::SetVideoMotionShutterCap {
            cap: MotionShutterCap::Max {
                shutter: ExposureTime::new(Duration::from_millis(8)).expect("выдержка"),
            },
        },
        CameraCommand::SetStreamingPause {
            pause: StreamingPause::Paused,
        },
        CameraCommand::SetStreamingPause {
            pause: StreamingPause::Running,
        },
    ];
    // Жизненный цикл и внутреннее: запись видео, фон.
    let lifecycle = [
        CameraCommand::SetThreeAProfile {
            profile: ThreeAProfile::Video,
        },
        CameraCommand::SetOpticalStabilization {
            control: OpticalStabilizationControl::On,
        },
        CameraCommand::SetVideoRecordingActivity {
            activity: VideoRecordingActivity::Active,
        },
        CameraCommand::SetVideoLensLock {
            policy: VideoLensLockPolicy::LockRearLens,
        },
        CameraCommand::SetStandbyPolicy {
            policy: StandbyPolicy::UpToFrameRate(TargetFrameRate::new(30).expect("30 к/с")),
        },
        CameraCommand::EnterBackground,
        CameraCommand::EnterForeground,
    ];
    for command in settings_consequences.into_iter().chain(lifecycle) {
        let name = command.name();
        assert_eq!(
            lens.rig.send(command),
            CommandOutcome::Accepted,
            "команда {name} должна быть принята"
        );
    }
    let lines = probe.finish(&path);

    let inputs = inputs_of(&path);
    assert!(
        inputs.is_empty(),
        "следствия настроек и жизненный цикл входами не пишутся: {inputs:?}"
    );
    // Наблюдение «движок принял защиту от мерцания» осталось обычным действием: команды до журнала дошли.
    assert!(
        lines
            .iter()
            .any(|line| line["k"] == "action" && line["action"] == "flicker_protection"),
        "команда дошла до журнала, но входом не стала: {lines:?}"
    );
}

#[test]
fn every_lens_intent_the_engine_received_is_written_and_a_repeat_of_the_same_value_is_not() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    let publish = |lens: &mut LensRig, standby: StandbyDemand| {
        lens.intents.publish(LensIntent {
            facing: LensFacing::Back,
            ratio: ZoomRatio::new(1.2).expect("коэффициент"),
            gesture: ZoomGesture::Continuous,
            standby,
        });
        lens.poll();
    };

    publish(&mut lens, StandbyDemand::NotNeeded);
    let first_frame = last_processed_frame(&lens);
    // Точно то же значение второй раз: движок его получил, но оно ничего не меняет.
    publish(&mut lens, StandbyDemand::NotNeeded);
    // Тот же выбор человека, но экран попросил греть соседей: спрос влияет на движок, это новое намерение.
    publish(&mut lens, StandbyDemand::KeepNeighbourWarm);
    lens.frames(2);
    let later_frame = last_processed_frame(&lens);
    lens.intent_discrete(LensFacing::Back, 1.0);
    probe.finish(&path);

    let written: Vec<_> = inputs_of(&path)
        .into_iter()
        .filter_map(|line| match line.input {
            JournalInput::LensIntent(action) => Some((action.context, action.body)),
            _ => None,
        })
        .collect();
    assert_eq!(
        written.len(),
        3,
        "повтор значения не записан, смена спроса записана: {written:?}"
    );
    assert_eq!(
        written[0].0.after,
        Some(first_frame),
        "первое намерение — после кадров прогрева"
    );
    assert_eq!(written[0].1.facing, CameraFacing::Back);
    assert!((written[0].1.ratio - 1.2).abs() < 1e-6);
    assert_eq!(written[0].1.gesture, LensIntentGesture::Continuous);
    assert_eq!(written[0].1.standby, Some(LensStandbyDemand::NotNeeded));
    assert!((written[1].1.ratio - 1.2).abs() < 1e-6);
    assert_eq!(written[1].1.standby, Some(LensStandbyDemand::KeepNeighbourWarm));
    assert_eq!(
        written[2].0.after,
        Some(later_frame),
        "третье — после кадров, что прошли между ними"
    );
    assert!((written[2].1.ratio - 1.0).abs() < 1e-6);
    assert_eq!(written[2].1.gesture, LensIntentGesture::Discrete);
}

/// Что человек выставил за запись: используется в проверке повтора в начале нового файла.
fn set_human_state(lens: &mut LensRig) {
    lens.intent(LensFacing::Back, 1.2);
    let controls = ManualControl {
        iso: Control::Manual(Iso::new(200).expect("ISO")),
        shutter: Control::Manual(ExposureTime::new(Duration::from_millis(4)).expect("выдержка")),
        ..ManualControl::AUTOMATIC
    };
    let rig = &mut lens.rig;
    assert_eq!(
        rig.send(CameraCommand::ApplyControls { controls }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetExposureBias { bias: bias(1.5) }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::LockFocusAndExposureAt { point: center() }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetVideoTorchMode {
            mode: VideoTorchMode::On
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Paused
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetWhite {
            setting: setting(5_200.0, 0.01),
            transition: WhiteTransition::Immediate,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::FollowWhite {
            source: WhiteSourceId::PHONE
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetWhiteFollowPause {
            pause: WhiteFollowPause::Paused
        }),
        CommandOutcome::Accepted
    );
}

/// Входы с причиной «начало файла»: имя вида и сам вход.
fn repeated(lines: &[InputLine]) -> Vec<&InputLine> {
    lines
        .iter()
        .filter(|line| match &line.input {
            JournalInput::LensIntent(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::MeteringPoint(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::MeteringPointReset(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::ExposureBias(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::ManualExposure(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::WhiteManual(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::WhiteTake(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::WhiteFollow(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::WhiteFollowPause(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::Torch(action) => action.context.cause == InputCause::JournalFileStart,
            JournalInput::ExposureTrackingPause(action) => action.context.cause == InputCause::JournalFileStart,
            _ => false,
        })
        .collect()
}

#[test]
fn the_state_set_long_before_a_new_file_is_repeated_at_its_start_with_every_layer_off_and_not_without_a_new_file() {
    let probe = JournalProbe::with_layers(&[]);
    let first_file = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    set_human_state(&mut lens);
    lens.frames(4);
    probe.finish(&first_file);
    assert!(
        repeated(&inputs_of(&first_file)).is_empty(),
        "без нового файла повтора нет"
    );

    // Новый файл: человек давно ничего не трогал, но состояние в силе обязано оказаться в начале файла.
    let second_file = started_path(probe.start_recording());
    lens.frames(1);
    let anchor_of_repeat = last_processed_frame(&lens);
    // Команда уже внутри нового файла: прежнее состояние обязано стоять РАНЬШЕ неё по сквозному номеру.
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposureBias { bias: bias(-2.0) }),
        CommandOutcome::Accepted
    );
    lens.frames(4);
    probe.finish(&second_file);

    let lines = inputs_of(&second_file);
    let repeats = repeated(&lines);
    let kinds: Vec<_> = repeats.iter().map(|line| line.input.kind()).collect();
    use frame_journal::record::InputKind as Kind;
    assert_eq!(
        kinds,
        vec![
            Kind::LensIntent,
            Kind::MeteringPoint,
            Kind::ExposureBias,
            Kind::ManualExposure,
            Kind::WhiteManual,
            Kind::WhiteFollow,
            Kind::WhiteFollowPause,
            Kind::Torch,
            Kind::ExposureTrackingPause,
        ],
        "по одному разу каждое намерение, один раз на файл"
    );
    for line in &repeats {
        let context = match &line.input {
            JournalInput::LensIntent(action) => action.context,
            JournalInput::MeteringPoint(action) => action.context,
            JournalInput::ExposureBias(action) => action.context,
            JournalInput::ManualExposure(action) => action.context,
            JournalInput::WhiteManual(action) => action.context,
            JournalInput::WhiteFollow(action) => action.context,
            JournalInput::WhiteFollowPause(action) => action.context,
            JournalInput::Torch(action) => action.context,
            JournalInput::ExposureTrackingPause(action) => action.context,
            other => panic!("неожиданный повтор {other:?}"),
        };
        assert_eq!(
            context.after,
            Some(anchor_of_repeat),
            "повтор стоит после кадра, обработанного к его записи"
        );
    }
    // Значения — то, что человек выставил, а не умолчания.
    let value_of = |kind: Kind| {
        repeats
            .iter()
            .find(|line| line.input.kind() == kind)
            .map(|line| &line.input)
    };
    let Some(JournalInput::LensIntent(lens_intent)) = value_of(Kind::LensIntent) else {
        panic!("нет намерения объектива");
    };
    assert_eq!(lens_intent.body.facing, CameraFacing::Back);
    assert!((lens_intent.body.ratio - 1.2).abs() < 1e-6);
    let Some(JournalInput::MeteringPoint(point)) = value_of(Kind::MeteringPoint) else {
        panic!("нет точки замера");
    };
    assert_eq!(point.body.lock, LockState::Locked);
    let Some(JournalInput::ExposureBias(repeated_bias)) = value_of(Kind::ExposureBias) else {
        panic!("нет поправки EV");
    };
    assert_eq!(
        repeated_bias.body.ev, 1.5,
        "повторена поправка ДО новой команды, а не после неё"
    );
    let Some(JournalInput::ManualExposure(manual)) = value_of(Kind::ManualExposure) else {
        panic!("нет ручных значений");
    };
    assert_eq!(manual.body.iso, ManualValue::Manual(200));
    assert_eq!(manual.body.shutter_ns, ManualValue::Manual(4_000_000));
    assert_eq!(manual.body.focus, Some(ManualValue::Auto));
    let Some(JournalInput::WhiteFollowPause(pause)) = value_of(Kind::WhiteFollowPause) else {
        panic!("нет паузы слежения");
    };
    assert_eq!(pause.body.pause, FollowPause::Paused);
    let Some(JournalInput::Torch(torch)) = value_of(Kind::Torch) else {
        panic!("нет фонарика");
    };
    assert_eq!(torch.body.mode, TorchModeRecord::On);
    let Some(JournalInput::ExposureTrackingPause(exposure_pause)) = value_of(Kind::ExposureTrackingPause) else {
        panic!("нет паузы автоэкспозиции");
    };
    assert_eq!(exposure_pause.body.pause, ExposureTrackingPauseRecord::Paused);

    // Порядок: повтор поправки стоит раньше новой команды (по сквозному номеру).
    let commanded = lines
        .iter()
        .find(|line| matches!(&line.input, JournalInput::ExposureBias(action) if action.context.cause == InputCause::Command))
        .expect("новая команда записана");
    let repeated_ev = repeats
        .iter()
        .find(|line| line.input.kind() == Kind::ExposureBias)
        .expect("повтор поправки");
    assert!(repeated_ev.n < commanded.n, "прежнее состояние стоит раньше изменения");
}

#[test]
fn the_first_command_or_intent_of_a_new_file_finds_the_previous_state_repeated_before_it() {
    let probe = JournalProbe::with_layers(&[]);
    let first_file = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    set_human_state(&mut lens);
    lens.frames(2);
    probe.finish(&first_file);

    // Новый файл, и первым же входом движка идёт человек: ни одного кадра между файлом и входом не было.
    let second_file = started_path(probe.start_recording());
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposureBias { bias: bias(-2.0) }),
        CommandOutcome::Accepted
    );
    lens.intent_discrete(LensFacing::Back, 1.0);
    probe.finish(&second_file);

    let lines = inputs_of(&second_file);
    let bias_lines: Vec<&InputLine> = lines
        .iter()
        .filter(|line| line.input.kind() == frame_journal::record::InputKind::ExposureBias)
        .collect();
    assert_eq!(bias_lines.len(), 2, "повтор и сама команда: {bias_lines:?}");
    let JournalInput::ExposureBias(repeat) = &bias_lines[0].input else {
        panic!("первой стоит поправка");
    };
    let JournalInput::ExposureBias(command) = &bias_lines[1].input else {
        panic!("второй стоит поправка");
    };
    assert_eq!(
        (repeat.context.cause, repeat.body.ev),
        (InputCause::JournalFileStart, 1.5),
        "сначала состояние, которое действовало на начало файла"
    );
    assert_eq!((command.context.cause, command.body.ev), (InputCause::Command, -2.0));
    assert!(bias_lines[0].n < bias_lines[1].n);

    let intents: Vec<(InputCause, f32)> = lines
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::LensIntent(action) => Some((action.context.cause, action.body.ratio)),
            _ => None,
        })
        .collect();
    assert_eq!(
        intents,
        vec![(InputCause::JournalFileStart, 1.2), (InputCause::Command, 1.0)],
        "намерение объектива: прежнее повторено до принятия нового"
    );
}

#[test]
fn the_first_lens_intent_of_a_new_file_finds_the_previous_intent_repeated_before_it() {
    let probe = JournalProbe::with_layers(&[]);
    let first_file = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    lens.intent(LensFacing::Back, 1.2);
    probe.finish(&first_file);

    // Новый файл, первый вход движка в нём — намерение объектива (ни команд, ни кадров до него).
    let second_file = started_path(probe.start_recording());
    lens.intent_discrete(LensFacing::Back, 1.1);
    probe.finish(&second_file);

    let intents: Vec<(InputCause, f32)> = inputs_of(&second_file)
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::LensIntent(action) => Some((action.context.cause, action.body.ratio)),
            _ => None,
        })
        .collect();
    assert_eq!(
        intents,
        vec![(InputCause::JournalFileStart, 1.2), (InputCause::Command, 1.1)],
        "прежнее намерение стоит до нового"
    );
}

#[test]
fn the_exposure_tracking_pause_set_by_the_screen_is_an_input_after_the_frame_it_was_set_on() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());

    let paused_on = last_processed_frame(&lens);
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Paused
        }),
        CommandOutcome::Accepted
    );
    lens.frames(3);
    let resumed_on = last_processed_frame(&lens);
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Running
        }),
        CommandOutcome::Accepted
    );
    // Повтор того же значения движок отвергает как «уже так»: записи нет.
    assert_eq!(
        lens.rig.send(CameraCommand::SetExposurePause {
            pause: ExposureTrackingPause::Running
        }),
        CommandOutcome::AlreadyInState
    );
    probe.finish(&path);

    let pauses: Vec<_> = inputs_of(&path)
        .into_iter()
        .filter_map(|line| match line.input {
            JournalInput::ExposureTrackingPause(action) => Some((action.context.after, action.body.pause)),
            _ => None,
        })
        .collect();
    assert_eq!(
        pauses,
        vec![
            (Some(paused_on), ExposureTrackingPauseRecord::Paused),
            (Some(resumed_on), ExposureTrackingPauseRecord::Running),
        ]
    );
}

#[test]
fn a_white_taken_from_a_source_is_repeated_as_the_value_held_and_never_as_a_take_request() {
    use super::white_support::{ready, white_wiring};
    use crate::white::{WhiteMemoryLoad, WhiteRequestState};

    let probe = JournalProbe::with_layers(&[]);
    let first_file = started_path(probe.start_recording());
    let config = CameraEngineConfig::default();
    let (white, outside) = white_wiring(WhiteMemoryLoad::NothingRemembered);
    let wiring = ThreeAWiring::vendor(&config.three_a).with_white(white);
    let mut rig = Rig::with_wiring_and_journal(config, wiring, probe.sink());
    rig.start_streaming_on_wide();
    rig.frame_after(Duration::ZERO);
    assert_eq!(
        rig.send(CameraCommand::TakeWhite {
            source: WhiteSourceId::PHONE,
            transition: WhiteTransition::Immediate,
        }),
        CommandOutcome::Accepted
    );
    let WhiteRequestState::Waiting { request, .. } = rig.white_status().request else {
        panic!("заявка источнику выдана");
    };
    rig.deliver_answer(&outside, ready(request.0, setting(4_300.0, 0.005)));
    let held_now = rig.held();
    assert_eq!(
        held_now.setting.temperature.kelvin(),
        4_300.0,
        "белая взята у источника"
    );
    probe.finish(&first_file);

    let second_file = started_path(probe.start_recording());
    rig.frame_after(Duration::from_millis(16));
    probe.finish(&second_file);

    let lines = inputs_of(&second_file);
    let held: Vec<_> = lines
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::WhiteHeld(action) => Some((action.context.cause, action.body.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(held.len(), 1, "значение белой повторено один раз: {lines:?}");
    assert_eq!(held[0].0, InputCause::JournalFileStart);
    assert_eq!(held[0].1.source, "phone");
    assert_eq!(
        held[0].1.kelvin,
        held_now.setting.temperature.kelvin(),
        "значение, которое движок держит сейчас"
    );
    assert_eq!(held[0].1.duv, held_now.setting.tint.duv());
    assert!(
        lines
            .iter()
            .all(|line| !matches!(line.input, JournalInput::WhiteTake(_))),
        "просьба «взять белое» не повторяется: порт переиграл бы её на другом кадре"
    );
}

#[test]
fn the_follow_speed_chosen_by_the_settings_is_not_an_input() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut lens = LensRig::streaming_on_wide_with_journal(probe.sink());
    assert_eq!(
        lens.rig.send(CameraCommand::SetWhiteFollowSpeed {
            speed: crate::white::WhiteFollowSpeed::from_millis(1_500).expect("скорость"),
        }),
        CommandOutcome::Accepted
    );
    let lines = probe.finish(&path);

    assert!(inputs_of(&path).is_empty(), "скорость слежения — следствие настроек");
    assert!(
        lines
            .iter()
            .any(|line| line["k"] == "action" && line["action"] == "white_follow_speed"),
        "наблюдение осталось обычным действием: {lines:?}"
    );
}
