//! Действия человека, точка тапа, фокус и белое в журнале («чёрный ящик»): запись даёт только то, что движок
//! принял и сделал (E24, E43); сбой фокуса идёт и событием основы, и записью слоя; счётчики сходятся (E21).

use camera_contract::auto_exposure::CameraTag;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso, ManualControl};
use camera_contract::fixtures::camera_id;
use camera_contract::scene_change::{PointObsolete, PointObsoleteCause};
use camera_contract::three_a::{AfState, FlickerProtectionSetting, MainsFrequency, PointRequestId};
use camera_contract::white::{WhiteAdjustment, WhiteSourceId, WhiteTransition};
use frame_journal::JournalLayer;
use serde_json::Value;

use super::journal_three_a::{feed_fake_frames, of_kind};
use super::three_a_own::OwnRig;
use super::three_a_support::*;
use super::white_support::{ready, setting, white_wiring};
use super::*;
use crate::backend::{BackendFailure, RequestFailure};
use crate::journal_test_support::{JournalProbe, records_with, started_path};
use crate::white::WhiteMemoryLoad;

/// Стенд с вендорским AE и журналом; запись уже идёт, поток запущен.
fn recording_rig(layers: &[JournalLayer]) -> (Rig, JournalProbe, std::path::PathBuf) {
    let probe = JournalProbe::with_layers(layers);
    let path = started_path(probe.start_recording());
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), probe.sink());
    rig.start_streaming_on_wide();
    (rig, probe, path)
}

fn actions(lines: &[Value], name: &str) -> Vec<Value> {
    records_with(lines, "action", "action", name)
}

fn events(lines: &[Value], name: &str) -> Vec<Value> {
    records_with(lines, "event", "event", name)
}

fn manual_control(iso: u32, shutter_ms: u64) -> ManualControl {
    ManualControl {
        iso: Control::Manual(Iso::new(iso).expect("ISO")),
        shutter: Control::Manual(ExposureTime::new(Duration::from_millis(shutter_ms)).expect("выдержка")),
        ..ManualControl::AUTOMATIC
    }
}

#[test]
fn accepted_taps_and_exposure_commands_are_written_as_actions_with_the_state_the_engine_took() {
    let (mut rig, probe, path) = recording_rig(&[]);

    assert_eq!(
        rig.send(CameraCommand::FocusAndExposeAt { point: upper_left() }),
        CommandOutcome::Accepted
    );
    let tap_request = rig.last_command_id().0;
    assert_eq!(
        rig.send(CameraCommand::LockFocusAndExposureAt { point: center() }),
        CommandOutcome::Accepted
    );
    let lock_request = rig.last_command_id().0;
    assert_eq!(rig.send(CameraCommand::ResetPointOfInterest), CommandOutcome::Accepted);
    // Тот же сброс второй раз ничего не меняет: движок отвечает «уже так» — действия нет.
    assert_eq!(
        rig.send(CameraCommand::ResetPointOfInterest),
        CommandOutcome::AlreadyInState
    );
    let bias = ExposureBias::from_ev(1.5).expect("EV");
    assert_eq!(
        rig.send(CameraCommand::SetExposureBias { bias }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetExposureBias { bias }),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(
        rig.send(CameraCommand::ApplyControls {
            controls: manual_control(200, 4)
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::AdjustExposure {
            adjustment: camera_contract::control::ManualExposureAdjustment::Shutter {
                value: Control::Manual(ExposureTime::new(Duration::from_millis(8)).expect("выдержка"))
            }
        }),
        CommandOutcome::Accepted
    );
    // Вендорский AE не умеет «одна величина ручная, другая авто»: отказ действием не становится.
    assert!(matches!(
        rig.send(CameraCommand::AdjustExposure {
            adjustment: camera_contract::control::ManualExposureAdjustment::Iso { value: Control::Auto }
        }),
        CommandOutcome::Unsupported(_)
    ));
    assert_eq!(
        rig.send(CameraCommand::SetFlickerProtection {
            setting: FlickerProtectionSetting::Protect(MainsFrequency::Hz60)
        }),
        CommandOutcome::Accepted
    );
    let lines = probe.finish(&path);

    let points = actions(&lines, "metering_point");
    assert_eq!(points.len(), 2, "две принятые точки: {lines:?}");
    assert_eq!(points[0]["request"].as_u64(), Some(tap_request));
    assert_eq!(points[0]["lock"], "unlocked");
    let rect: Vec<f64> = points[0]["rect"]
        .as_array()
        .expect("область точки")
        .iter()
        .map(|v| v.as_f64().expect("число"))
        .collect();
    assert!(
        (rect[0] + rect[2] / 2.0 - 0.25).abs() < 1e-6 && (rect[1] + rect[3] / 2.0 - 0.25).abs() < 1e-6,
        "центр области — точка тапа (0,25; 0,25): {rect:?}"
    );
    assert_eq!(points[1]["request"].as_u64(), Some(lock_request));
    assert_eq!(points[1]["lock"], "locked");
    assert_eq!(
        actions(&lines, "metering_point_reset").len(),
        1,
        "повторный сброс не записан"
    );
    let biases = actions(&lines, "exposure_bias");
    // Первая запись — команда EV; повтор того же значения не записан. Вторая — набор ручных значений вернул
    // компенсацию в 0, и это тоже изменение, которое движок принял.
    assert_eq!(biases.len(), 2, "{lines:?}");
    assert_eq!(biases[0]["ev"].as_f64(), Some(1.5));
    assert_eq!(biases[1]["ev"].as_f64(), Some(0.0));
    let manual = actions(&lines, "manual_exposure");
    assert_eq!(manual.len(), 2, "отказ вендорского AE не записан: {lines:?}");
    assert_eq!(manual[0]["iso"]["mode"], "manual");
    assert_eq!(manual[0]["iso"]["value"].as_u64(), Some(200));
    assert_eq!(manual[0]["shutter_ns"]["value"].as_i64(), Some(4_000_000));
    assert_eq!(
        manual[0]["focus"]["mode"], "auto",
        "полный набор значений несёт и фокус"
    );
    assert_eq!(manual[1]["iso"]["value"].as_u64(), Some(200), "ISO остался ручным");
    assert_eq!(
        manual[1]["shutter_ns"]["value"].as_i64(),
        Some(8_000_000),
        "выдержку поменяли"
    );
    assert!(manual[1].get("focus").is_none(), "точечная правка фокус не трогает");
    assert_eq!(actions(&lines, "flicker_protection")[0]["mode"], "60hz");
}

#[test]
fn the_video_torch_mode_is_an_action_only_when_it_really_changes_and_without_any_layer() {
    use camera_contract::flash::VideoTorchMode;

    let (mut rig, probe, path) = recording_rig(&[]);
    assert_eq!(
        rig.send(CameraCommand::SetVideoTorchMode {
            mode: VideoTorchMode::On
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetVideoTorchMode {
            mode: VideoTorchMode::On
        }),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(
        rig.send(CameraCommand::SetVideoTorchMode {
            mode: VideoTorchMode::Auto
        }),
        CommandOutcome::Accepted
    );
    let lines = probe.finish(&path);

    let torch = actions(&lines, "torch");
    let modes: Vec<&str> = torch.iter().map(|line| line["mode"].as_str().expect("режим")).collect();
    assert_eq!(modes, vec!["on", "auto"], "повтор того же режима не записан: {lines:?}");
}

/// Один сценарий записи ролика с фонариком `mode` при цели AE `target` (с·ISO для среднего серого): исходы решения
/// `Auto`, которые легли в журнал.
fn torch_decisions(mode: camera_contract::flash::VideoTorchMode, target: f64) -> Vec<bool> {
    use camera_contract::auto_exposure::ProposalConvergence;
    use camera_contract::flash::VideoRecordingActivity;

    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut own = OwnRig::with_journal(probe.sink());
    let first = own.feed_repeating(None);
    own.propose(first, target, ProposalConvergence::Settled);
    own.rig.send(CameraCommand::SetVideoTorchMode { mode });
    own.rig.send(CameraCommand::SetVideoRecordingActivity {
        activity: VideoRecordingActivity::Active,
    });
    // Тот же сигнал второй раз решения не принимает.
    own.rig.send(CameraCommand::SetVideoRecordingActivity {
        activity: VideoRecordingActivity::Active,
    });
    let lines = probe.finish(&path);
    actions(&lines, "torch_auto_latched")
        .iter()
        .map(|line| line["lit"].as_bool().expect("исход решения"))
        .collect()
}

#[test]
fn the_auto_torch_decision_is_written_once_with_the_real_outcome_and_only_in_auto_mode() {
    use camera_contract::flash::VideoTorchMode;

    // Порог тёмной сцены — 5,5 в log2(с·ISO), то есть около 45 с·ISO.
    assert_eq!(
        torch_decisions(VideoTorchMode::Auto, 100.0),
        vec![true],
        "темно — фонарик защёлкнут"
    );
    assert_eq!(
        torch_decisions(VideoTorchMode::Auto, 0.4),
        vec![false],
        "светло — решение «не гореть» тоже записано"
    );
    assert!(
        torch_decisions(VideoTorchMode::On, 100.0).is_empty(),
        "ручной режим решения не принимает"
    );
    assert!(torch_decisions(VideoTorchMode::Off, 100.0).is_empty());
}

#[test]
fn choosing_auto_in_the_middle_of_a_recording_decides_once_and_the_repeat_of_auto_does_not() {
    use camera_contract::auto_exposure::ProposalConvergence;
    use camera_contract::flash::{VideoRecordingActivity, VideoTorchMode};

    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let mut own = OwnRig::with_journal(probe.sink());
    let first = own.feed_repeating(None);
    own.propose(first, 100.0, ProposalConvergence::Settled);
    own.rig.send(CameraCommand::SetVideoRecordingActivity {
        activity: VideoRecordingActivity::Active,
    });
    assert_eq!(
        own.rig.send(CameraCommand::SetVideoTorchMode {
            mode: VideoTorchMode::Auto
        }),
        CommandOutcome::Accepted
    );
    // Фонарик уже защёлкнут: повтор выбора `Auto` нового решения не принимает.
    own.rig.send(CameraCommand::SetVideoTorchMode {
        mode: VideoTorchMode::Auto,
    });
    let lines = probe.finish(&path);

    let decisions: Vec<bool> = actions(&lines, "torch_auto_latched")
        .iter()
        .map(|line| line["lit"].as_bool().expect("исход решения"))
        .collect();
    assert_eq!(decisions, vec![true]);
    assert_eq!(
        actions(&lines, "torch").len(),
        1,
        "выбор режима — действие человека, отдельно от решения"
    );
}

#[test]
fn rejected_commands_leave_no_action_but_a_refused_white_take_is_an_event() {
    let (mut rig, probe, path) = recording_rig(&[]);
    // Поток остановлен: тап и «взять белое» отклоняются движком как неуместные.
    rig.send(CameraCommand::StopStreaming);
    assert_eq!(
        rig.send(CameraCommand::FocusAndExposeAt { point: center() }),
        CommandOutcome::InvalidState(crate::command::InvalidStateReason::NotStreaming)
    );
    assert_eq!(
        rig.send(CameraCommand::TakeWhite {
            source: WhiteSourceId::PHONE,
            transition: WhiteTransition::Immediate
        }),
        CommandOutcome::InvalidState(crate::command::InvalidStateReason::NotStreaming)
    );
    let lines = probe.finish(&path);

    assert!(
        actions(&lines, "metering_point").is_empty(),
        "отклонённый тап не действие: {lines:?}"
    );
    assert!(actions(&lines, "white_take").is_empty());
    let refused = events(&lines, "white_take_refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["reason"], "not_streaming");
}

#[test]
fn white_commands_write_the_applied_value_and_the_same_value_twice_writes_nothing() {
    let probe = JournalProbe::with_layers(&[]);
    let path = started_path(probe.start_recording());
    let (white, _outside) = white_wiring(WhiteMemoryLoad::NothingRemembered);
    let config = CameraEngineConfig::default();
    let wiring = ThreeAWiring::vendor(&config.three_a).with_white(white);
    let mut rig = Rig::with_wiring_and_journal(config, wiring, probe.sink());
    rig.start_streaming_on_wide();

    let manual = setting(4_000.0, 0.01);
    let over_half_second = WhiteTransition::Over(Duration::from_millis(500));
    assert_eq!(
        rig.send(CameraCommand::SetWhite {
            setting: manual,
            transition: over_half_second
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetWhite {
            setting: manual,
            transition: over_half_second
        }),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(
        rig.send(CameraCommand::AdjustWhite {
            adjustment: WhiteAdjustment::Temperature(
                camera_contract::control::ColorTemperature::from_kelvin(5_000.0).expect("К")
            ),
            transition: WhiteTransition::Immediate
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::TakeWhite {
            source: WhiteSourceId::PHONE,
            transition: WhiteTransition::Immediate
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
        rig.send(CameraCommand::SetWhiteFollowSpeed {
            speed: crate::white::WhiteFollowSpeed::from_millis(800).expect("скорость")
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetWhiteFollowPause {
            pause: crate::white::WhiteFollowPause::Paused
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.send(CameraCommand::SetWhiteResumeRule {
            rule: crate::white::WhiteResumeRule::KeepLast
        }),
        CommandOutcome::Accepted
    );
    let lines = probe.finish(&path);

    let set = actions(&lines, "white_manual");
    assert_eq!(set.len(), 1, "второй такой же SetWhite не записан: {lines:?}");
    assert_eq!(set[0]["kelvin"].as_f64(), Some(4_000.0));
    assert_eq!(set[0]["duv"].as_f64(), Some(0.01));
    assert_eq!(set[0]["transition"]["kind"], "over");
    assert_eq!(set[0]["transition"]["duration_ms"].as_u64(), Some(500));
    let adjust = actions(&lines, "white_adjust");
    assert_eq!(adjust[0]["axis"], "temperature");
    assert_eq!(adjust[0]["value"].as_f64(), Some(5_000.0));
    assert_eq!(actions(&lines, "white_take")[0]["source"], "phone");
    assert_eq!(actions(&lines, "white_follow")[0]["source"], "phone");
    assert_eq!(actions(&lines, "white_follow_speed")[0]["speed_ms"].as_u64(), Some(800));
    assert_eq!(actions(&lines, "white_follow_pause")[0]["pause"], "paused");
    assert_eq!(actions(&lines, "white_resume_rule")[0]["rule"], "keep_last");
}

#[test]
fn the_white_state_carries_the_published_generation_origin_and_follow_mode() {
    let probe = JournalProbe::with_layers(&[JournalLayer::White]);
    let path = started_path(probe.start_recording());
    let (white, outside) = white_wiring(WhiteMemoryLoad::NothingRemembered);
    let config = CameraEngineConfig::default();
    let wiring = ThreeAWiring::vendor(&config.three_a).with_white(white);
    let mut rig = Rig::with_wiring_and_journal(config, wiring, probe.sink());
    rig.start_streaming_on_wide();

    rig.send(CameraCommand::SetWhite {
        setting: setting(5_000.0, 0.0),
        transition: WhiteTransition::Immediate,
    });
    let manual_generation = outside.generation();
    // Телефон отвечает ТЕМ ЖЕ значением: белая та же, меняется только происхождение.
    rig.send(CameraCommand::TakeWhite {
        source: WhiteSourceId::PHONE,
        transition: WhiteTransition::Immediate,
    });
    let request = outside.directive().request.expect("заявка висит").id.0;
    rig.deliver_answer(&outside, ready(request, setting(5_000.0, 0.0)));
    let after_answer = outside.generation();
    rig.send(CameraCommand::FollowWhite {
        source: WhiteSourceId::PHONE,
    });
    rig.send(CameraCommand::SetWhiteFollowPause {
        pause: crate::white::WhiteFollowPause::Paused,
    });
    let lines = probe.finish(&path);

    let states = of_kind(&lines, "white_state");
    let causes: Vec<&str> = states
        .iter()
        .map(|line| line["cause"].as_str().expect("причина"))
        .collect();
    assert!(causes.contains(&"changed"), "ручное белое — changed: {causes:?}");
    assert!(
        causes.contains(&"origin_changed"),
        "то же значение, но источник вместо руки — origin_changed: {causes:?}"
    );
    let manual = states
        .iter()
        .find(|line| line["cause"] == "changed" && line["held"]["origin"]["kind"] == "manual")
        .expect("запись о ручном белом");
    assert_eq!(manual["held"]["kelvin"].as_f64(), Some(5_000.0));
    assert_eq!(manual["follow"]["kind"], "off");
    assert_eq!(
        manual["generation"].as_u64(),
        Some(manual_generation),
        "поколение последней публикации указания"
    );
    let origin_changed = states
        .iter()
        .find(|line| line["cause"] == "origin_changed")
        .expect("запись о смене источника");
    assert_eq!(origin_changed["held"]["origin"]["kind"], "source");
    assert_eq!(origin_changed["held"]["origin"]["source"], "phone");
    assert_eq!(origin_changed["generation"].as_u64(), Some(after_answer));
    let last = states.last().expect("записи есть");
    assert_eq!(last["follow"]["kind"], "paused", "пауза слежения видна: {last}");
    assert_eq!(last["follow"]["source"], "phone");
    assert_eq!(last["cause"], "follow_changed");
}

#[test]
fn the_white_state_is_repeated_for_each_new_file_and_not_otherwise() {
    let probe = JournalProbe::with_layers(&[JournalLayer::White]);
    let first = started_path(probe.start_recording());
    let (white, outside) = white_wiring(WhiteMemoryLoad::NothingRemembered);
    let config = CameraEngineConfig::default();
    let wiring = ThreeAWiring::vendor(&config.three_a).with_white(white);
    let mut rig = Rig::with_wiring_and_journal(config, wiring, probe.sink());
    rig.start_streaming_on_wide();
    rig.send(CameraCommand::SetWhite {
        setting: setting(4_500.0, 0.0),
        transition: WhiteTransition::Immediate,
    });
    feed_fake_frames(&mut rig, 5);
    let lines = probe.finish(&first);
    assert!(
        of_kind(&lines, "white_state")
            .iter()
            .all(|line| line["cause"] != "journal_file_start"),
        "в первом файле повторов нет: {lines:?}"
    );

    let second = started_path(probe.start_recording());
    feed_fake_frames(&mut rig, 5);
    let lines = probe.finish(&second);
    let repeats: Vec<Value> = of_kind(&lines, "white_state")
        .into_iter()
        .filter(|line| line["cause"] == "journal_file_start")
        .collect();
    assert_eq!(repeats.len(), 1, "один повтор на файл: {lines:?}");
    assert_eq!(repeats[0]["held"]["kelvin"].as_f64(), Some(4_500.0));
    assert_eq!(repeats[0]["generation"].as_u64(), Some(outside.generation()));
}

#[test]
fn a_tap_and_its_outcome_are_written_as_focus_states_and_a_timeout_is_also_an_event() {
    let (mut rig, probe, path) = recording_rig(&[JournalLayer::Focus]);
    rig.send(CameraCommand::FocusAndExposeAt { point: center() });
    let request = rig.last_command_id().0;
    let timeout = Duration::from_millis(CameraEngineConfig::default().three_a.focus_settle_timeout_ms);
    rig.advance(timeout);
    let counters = rig.engine.status().three_a.counters;
    let lines = probe.finish(&path);

    let states = of_kind(&lines, "focus_state");
    let scanning = states
        .iter()
        .find(|line| line["plan"]["kind"] == "single_shot")
        .expect("запись о тапе");
    assert_eq!(scanning["plan"]["request"].as_u64(), Some(request));
    assert_eq!(scanning["progress"]["kind"], "scanning");
    assert_eq!(scanning["progress"]["request"].as_u64(), Some(request));
    assert_eq!(scanning["cause"], "changed");
    let settled = states.last().expect("итог записан");
    assert_eq!(settled["progress"]["kind"], "settled");
    assert_eq!(settled["progress"]["outcome"], "timed_out");
    let failures = events(&lines, "focus_failed");
    assert_eq!(failures.len(), 1, "срок вышел один раз: {lines:?}");
    assert_eq!(failures[0]["request"].as_u64(), Some(request));
    assert_eq!(failures[0]["outcome"], "timed_out");
    assert_eq!(counters.focus_timeouts, 1, "прежний счётчик считает тот же сбой (E21)");
}

#[test]
fn a_focused_tap_is_a_state_only_and_a_refused_trigger_is_a_failure_event() {
    // Удачный исход: в слое, но не в сбоях основы.
    let (mut rig, probe, path) = recording_rig(&[JournalLayer::Focus]);
    rig.fake
        .push_af_states([AfState::ActiveScan, AfState::ActiveScan, AfState::FocusedLocked]);
    rig.send(CameraCommand::FocusAndExposeAt { point: center() });
    let request = PointRequestId(rig.last_command_id().0);
    for _ in 0..3 {
        rig.fake.complete_focus_trigger_frame(request);
        rig.pump();
    }
    let lines = probe.finish(&path);
    let last_state = of_kind(&lines, "focus_state").pop().expect("записи фокуса");
    assert_eq!(last_state["progress"]["kind"], "settled");
    assert_eq!(last_state["progress"]["outcome"], "focused");
    assert!(
        events(&lines, "focus_failed").is_empty(),
        "удачный фокус не сбой: {lines:?}"
    );

    // Триггер не дошёл до камеры.
    let (mut rig, probe, path) = recording_rig(&[]);
    rig.fake
        .push_trigger_result(Err(RequestFailure::Backend(BackendFailure {
            operation: "ACameraCaptureSession_capture",
            code: -10005,
            detail: "тест".to_owned(),
        })));
    rig.send(CameraCommand::FocusAndExposeAt { point: center() });
    let request = rig.last_command_id().0;
    let counters = rig.engine.status().three_a.counters;
    let lines = probe.finish(&path);
    let failures = events(&lines, "focus_failed");
    assert_eq!(failures.len(), 1, "{lines:?}");
    assert_eq!(failures[0]["request"].as_u64(), Some(request));
    assert_eq!(failures[0]["outcome"], "trigger_not_delivered");
    assert_eq!(
        counters.focus_trigger_failures, 1,
        "прежний счётчик считает тот же сбой (E21)"
    );
}

#[test]
fn the_focus_state_is_repeated_once_for_a_new_file() {
    let probe = JournalProbe::with_layers(&[JournalLayer::Focus]);
    let first = started_path(probe.start_recording());
    let mut rig = Rig::with_config_and_journal(CameraEngineConfig::default(), probe.sink());
    rig.start_streaming_on_wide();
    feed_fake_frames(&mut rig, 3);
    probe.finish(&first);

    let second = started_path(probe.start_recording());
    feed_fake_frames(&mut rig, 5);
    let lines = probe.finish(&second);

    let repeats: Vec<Value> = of_kind(&lines, "focus_state")
        .into_iter()
        .filter(|line| line["cause"] == "journal_file_start")
        .collect();
    assert_eq!(repeats.len(), 1, "{lines:?}");
    assert_eq!(repeats[0]["plan"]["kind"], "continuous");
    assert_eq!(repeats[0]["capture_intent"], "preview");
}

fn point_obsolete(request: PointRequestId, camera: &str, frame_ns: i64, cause: PointObsoleteCause) -> PointObsolete {
    PointObsolete {
        request,
        measured_on: CameraTag::of(&camera_id(camera)),
        frame: SensorTimestamp::from_nanos(frame_ns),
        cause,
    }
}

#[test]
fn point_release_attempts_are_written_with_the_same_outcomes_the_counters_count() {
    let probe = JournalProbe::with_layers(&[JournalLayer::Exposure]);
    let path = started_path(probe.start_recording());
    let mut own = OwnRig::with_journal(probe.sink());
    let first = own.feed_repeating(None);
    let frame_ns = |frame: i64| super::three_a_own::timestamp(frame);

    // 1. Сцена сменилась под незаблокированной точкой: точка снята.
    own.rig.send(CameraCommand::FocusAndExposeAt { point: upper_left() });
    let tapped = PointRequestId(own.rig.last_command_id().0);
    own.observe_point_obsolete(point_obsolete(
        tapped,
        "2",
        frame_ns(first),
        PointObsoleteCause::SceneChanged,
    ));
    // 2. Опоздавшее наблюдение про прошлый тап при новом тапе: чужой номер, точка не тронута.
    own.rig.send(CameraCommand::FocusAndExposeAt { point: center() });
    own.observe_point_obsolete(point_obsolete(
        tapped,
        "2",
        frame_ns(first + 1),
        PointObsoleteCause::RegionOutsideFrame,
    ));
    let second_tap = PointRequestId(own.rig.last_command_id().0);
    // 3. Наблюдение с чужой камеры.
    own.observe_point_obsolete(point_obsolete(
        second_tap,
        "3",
        frame_ns(first + 2),
        PointObsoleteCause::SceneChanged,
    ));
    // 4. Долгий тап держит точку блокировкой.
    own.rig.send(CameraCommand::LockFocusAndExposureAt { point: center() });
    let locked = PointRequestId(own.rig.last_command_id().0);
    own.observe_point_obsolete(point_obsolete(
        locked,
        "2",
        frame_ns(first + 3),
        PointObsoleteCause::SceneChanged,
    ));
    let counters = own.rig.engine.status().three_a.counters;
    let lines = probe.finish(&path);

    let released = of_kind(&lines, "ae_point_released");
    let outcomes: Vec<(&str, &str, Option<u64>)> = released
        .iter()
        .map(|line| {
            (
                line["cause"].as_str().expect("причина"),
                line["outcome"].as_str().expect("исход"),
                line["request"].as_u64(),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![
            ("scene_changed", "released", Some(tapped.0)),
            ("region_outside_frame", "other_request", Some(tapped.0)),
            ("scene_changed", "foreign_camera", Some(second_tap.0)),
            ("scene_changed", "held_by_lock", Some(locked.0)),
        ]
    );
    assert_eq!(counters.points_released, 1, "прежние счётчики: один исход «снята»");
    assert_eq!(counters.point_obsolete_ignored, 3, "и три «не применено» (E21)");
}

#[test]
fn a_camera_switch_that_drops_the_point_is_written_as_a_release_by_camera_switch() {
    let (mut rig, probe, path) = recording_rig(&[JournalLayer::Exposure]);
    rig.send(CameraCommand::FocusAndExposeAt { point: upper_left() });
    let tapped = rig.last_command_id().0;
    rig.send(CameraCommand::SwitchTo {
        role: camera_contract::ids::LensRole::UltraWide,
    });
    // Без точки смена камеры ничего не снимает.
    rig.send(CameraCommand::SwitchTo {
        role: camera_contract::ids::LensRole::Wide,
    });
    let lines = probe.finish(&path);

    let released = of_kind(&lines, "ae_point_released");
    assert_eq!(released.len(), 1, "{lines:?}");
    assert_eq!(released[0]["cause"], "camera_switch");
    assert_eq!(released[0]["outcome"], "released");
    assert_eq!(released[0]["request"].as_u64(), Some(tapped));
}
