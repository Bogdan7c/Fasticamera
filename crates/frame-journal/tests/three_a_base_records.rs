#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Действия и события основы про экспозицию, белое и фокус (сессия 05): точные строки и путь через настоящую службу.
//! Основа пишется при любом наборе слоёв (E12): здесь все слои выключены.

mod common;

use common::{TempDir, begin, enable, end, fast_config, read_lines, service_in};
use frame_journal::record::{
    ActionRecord, BaseRecord, CommandRefusal, EventRecord, FlickerProtectionMode, FocusFailure, FollowPause, LockState,
    ManualValue, ResultOrigin, StaticLabel, TorchModeRecord, TransitionKind, WhiteAxis, WhiteResumeRuleRecord,
};
use serde_json::{Value, json};

fn line_of(record: BaseRecord) -> String {
    serde_json::to_string(&record).unwrap()
}

fn action(record: ActionRecord) -> String {
    line_of(BaseRecord::Action(record))
}

fn event(record: EventRecord) -> String {
    line_of(BaseRecord::Event(record))
}

#[test]
fn metering_point_action_names_the_tap_its_rect_and_the_lock() {
    assert_eq!(
        action(ActionRecord::MeteringPoint {
            request: 7,
            rect: [0.25, 0.5, 0.125, 0.125],
            lock: LockState::Locked,
        }),
        r#"{"k":"action","action":"metering_point","request":7,"rect":[0.25,0.5,0.125,0.125],"lock":"locked"}"#
    );
    assert_eq!(
        action(ActionRecord::MeteringPointReset),
        r#"{"k":"action","action":"metering_point_reset"}"#
    );
}

/// Нечисло в прямоугольнике тапа не ломает строку: пишется `null` (правило сессии 03), строка остаётся валидным JSON.
#[test]
fn a_non_finite_rect_value_is_written_as_null() {
    let line = action(ActionRecord::MeteringPoint {
        request: 1,
        rect: [f32::NAN, 0.5, 0.125, 0.125],
        lock: LockState::Unlocked,
    });
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["rect"], json!([null, 0.5, 0.125, 0.125]));
}

#[test]
fn exposure_actions_distinguish_auto_from_a_manual_value() {
    assert_eq!(
        action(ActionRecord::ExposureBias { ev: -0.5 }),
        r#"{"k":"action","action":"exposure_bias","ev":-0.5}"#
    );
    assert_eq!(
        action(ActionRecord::ManualExposure {
            iso: ManualValue::Manual(400),
            shutter_ns: ManualValue::Auto,
            focus: None,
        }),
        r#"{"k":"action","action":"manual_exposure","iso":{"mode":"manual","value":400},"shutter_ns":{"mode":"auto"}}"#
    );
    assert_eq!(
        action(ActionRecord::ManualExposure {
            iso: ManualValue::Auto,
            shutter_ns: ManualValue::Manual(8_333_333),
            focus: Some(ManualValue::Manual(2.5)),
        }),
        concat!(
            r#"{"k":"action","action":"manual_exposure","iso":{"mode":"auto"},"#,
            r#""shutter_ns":{"mode":"manual","value":8333333},"focus":{"mode":"manual","value":2.5}}"#
        )
    );
    assert_eq!(
        action(ActionRecord::FlickerProtection {
            mode: FlickerProtectionMode::Mains60Hz
        }),
        r#"{"k":"action","action":"flicker_protection","mode":"60hz"}"#
    );
    assert_eq!(
        action(ActionRecord::MeteringPeriod { frames: 7 }),
        r#"{"k":"action","action":"metering_period","frames":7}"#
    );
    assert_eq!(
        action(ActionRecord::Torch {
            mode: TorchModeRecord::On
        }),
        r#"{"k":"action","action":"torch","mode":"on"}"#
    );
    assert_eq!(
        action(ActionRecord::Torch {
            mode: TorchModeRecord::Auto
        }),
        r#"{"k":"action","action":"torch","mode":"auto"}"#
    );
    assert_eq!(
        action(ActionRecord::TorchAutoLatched { lit: true }),
        r#"{"k":"action","action":"torch_auto_latched","lit":true}"#
    );
}

#[test]
fn white_actions_name_the_source_the_axis_and_the_transition() {
    assert_eq!(
        action(ActionRecord::WhiteTake {
            source: StaticLabel::new("phone"),
            transition: TransitionKind::Over { duration_ms: 300 },
        }),
        concat!(
            r#"{"k":"action","action":"white_take","source":"phone","#,
            r#""transition":{"kind":"over","duration_ms":300}}"#
        )
    );
    assert_eq!(
        action(ActionRecord::WhiteFollow {
            source: StaticLabel::new("phone")
        }),
        r#"{"k":"action","action":"white_follow","source":"phone"}"#
    );
    assert_eq!(
        action(ActionRecord::WhiteFollowSpeed { speed_ms: 1500 }),
        r#"{"k":"action","action":"white_follow_speed","speed_ms":1500}"#
    );
    assert_eq!(
        action(ActionRecord::WhiteFollowPause {
            pause: FollowPause::Paused
        }),
        r#"{"k":"action","action":"white_follow_pause","pause":"paused"}"#
    );
    assert_eq!(
        action(ActionRecord::WhiteManual {
            kelvin: 3200.0,
            duv: -0.0125,
            transition: TransitionKind::Immediate,
        }),
        concat!(
            r#"{"k":"action","action":"white_manual","kelvin":3200.0,"duv":-0.0125,"#,
            r#""transition":{"kind":"immediate"}}"#
        )
    );
    assert_eq!(
        action(ActionRecord::WhiteAdjust {
            axis: WhiteAxis::Tint,
            value: 0.005,
            transition: TransitionKind::Immediate,
        }),
        concat!(
            r#"{"k":"action","action":"white_adjust","axis":"tint","value":0.005,"#,
            r#""transition":{"kind":"immediate"}}"#
        )
    );
    assert_eq!(
        action(ActionRecord::WhiteResumeRule {
            rule: WhiteResumeRuleRecord::KeepLast
        }),
        r#"{"k":"action","action":"white_resume_rule","rule":"keep_last"}"#
    );
}

#[test]
fn focus_and_stamp_events_are_exact() {
    assert_eq!(
        event(EventRecord::FocusFailed {
            request: 7,
            outcome: FocusFailure::TriggerNotDelivered
        }),
        r#"{"k":"event","event":"focus_failed","request":7,"outcome":"trigger_not_delivered"}"#
    );
    assert_eq!(
        event(EventRecord::WhiteTakeRefused {
            reason: CommandRefusal::NotStreaming
        }),
        r#"{"k":"event","event":"white_take_refused","reason":"not_streaming"}"#
    );
    // Отказы «перезапусти поток» названы собственными словами, а не чужими причинами (сцена RAW, E100).
    assert_eq!(
        event(EventRecord::WhiteTakeRefused {
            reason: CommandRefusal::NothingToRestart
        }),
        r#"{"k":"event","event":"white_take_refused","reason":"nothing_to_restart"}"#
    );
    assert_eq!(
        event(EventRecord::WhiteTakeRefused {
            reason: CommandRefusal::RestartForbiddenDuringRecording
        }),
        r#"{"k":"event","event":"white_take_refused","reason":"restart_forbidden_during_recording"}"#
    );
    assert_eq!(
        event(EventRecord::AeMeasurementFailed {
            seq: Some(12),
            sensor_ns: None,
            reason: StaticLabel::new("meter_error"),
        }),
        r#"{"k":"event","event":"ae_measurement_failed","seq":12,"reason":"meter_error"}"#
    );
    assert_eq!(
        event(EventRecord::ExposureStampLost {
            seq: 9,
            sensor_ns: 9000,
            origin: ResultOrigin::Repeating
        }),
        r#"{"k":"event","event":"exposure_stamp_lost","seq":9,"sensor_ns":9000,"origin":"repeating"}"#
    );
}

/// Основа 3A-действий и событий пишется без единого слоя и попадает в `footer.counts` / `footer.events`.
#[test]
fn base_actions_and_events_are_written_with_no_layer_and_counted_in_the_footer() {
    let temp = TempDir::new("three-a-base");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "base.mov");

    sink.emit_base(|| BaseRecord::Action(ActionRecord::MeteringPointReset));
    sink.emit_base(|| BaseRecord::Action(ActionRecord::ExposureBias { ev: 1.0 }));
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::FocusFailed {
            request: 3,
            outcome: FocusFailure::TimedOut,
        })
    });
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["layers"], json!([]));
    let footer = lines.last().unwrap();
    assert_eq!(footer["counts"]["action"], 2);
    assert_eq!(footer["counts"]["event"], 1);
    assert_eq!(footer["events"]["focus_failed"], 1);
    let failed: Vec<&Value> = lines.iter().filter(|line| line["event"] == "focus_failed").collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["outcome"], "timed_out");
}
