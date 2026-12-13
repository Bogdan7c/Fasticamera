#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Записи слоёв `white` и `focus` как данные: точные строки, необязательные поля, имя источника белого, чтение обратно.

mod common;

use common::three_a as sample;
use frame_journal::record::{
    AfStateReading, FocusOutcomeKind, FocusPlanRecord, FocusProgressRecord, FocusRecord, FocusStateCause,
    HeldWhiteRecord, ThreeARecord, TransitionKind, WhiteAppliedFrom, WhiteFollowMode, WhiteOriginRecord, WhiteRamp,
    WhiteRecord, WhiteReveal, WhiteSourceName, WhiteStateCause,
};
use serde_json::json;

fn white_line(record: WhiteRecord) -> String {
    serde_json::to_string(&record).unwrap()
}

fn focus_line(record: FocusRecord) -> String {
    serde_json::to_string(&record).unwrap()
}

fn read_back(line: &str) -> ThreeARecord {
    let stamped = format!("{{\"t\":42,{}", line.strip_prefix('{').unwrap());
    ThreeARecord::parse_line(&stamped).unwrap().1
}

#[test]
fn white_frame_line_is_exact() {
    assert_eq!(
        white_line(WhiteRecord::WhiteFrame(sample::white_frame(20))),
        concat!(
            r#"{"k":"white_frame","seq":20,"sensor_ns":20000,"applied":{"mired":200.0,"duv":0.005},"#,
            r#""applied_xy":{"x":0.3457,"y":0.3585},"applied_from":"directive","#,
            r#""target":{"mired":160.0,"duv":0.0},"transition":{"state":"ramping","progress":0.5},"#,
            r#""directive_generation":4,"request":2,"cold_start":{"state":"show_forced","hidden":6}}"#,
        )
    );
}

/// Кадр без указания движка: запасное белое, цели и перехода нет — пишется только известное.
#[test]
fn white_frame_without_a_directive_has_no_target_generation_or_request() {
    let mut record = sample::white_frame(21);
    record.applied_from = WhiteAppliedFrom::NoDirective;
    record.applied = None;
    record.target = None;
    record.transition = WhiteRamp::None;
    record.directive_generation = None;
    record.request = None;
    record.cold_start = Some(WhiteReveal::Hide);
    assert_eq!(
        white_line(WhiteRecord::WhiteFrame(record)),
        concat!(
            r#"{"k":"white_frame","seq":21,"sensor_ns":21000,"#,
            r#""applied_xy":{"x":0.3457,"y":0.3585},"applied_from":"no_directive","#,
            r#""transition":{"state":"none"},"cold_start":{"state":"hide"}}"#,
        )
    );
}

#[test]
fn white_state_line_is_exact() {
    assert_eq!(
        white_line(WhiteRecord::WhiteState(sample::white_state())),
        concat!(
            r#"{"k":"white_state","generation":4,"cause":"followed","#,
            r#""held":{"kelvin":5000.0,"duv":0.0,"origin":{"kind":"source","source":"phone"}},"#,
            r#""follow":{"kind":"following","source":"phone"},"follow_speed_ms":1500,"#,
            r#""transition":{"kind":"over","duration_ms":300},"request":2,"resume_rule":"take_from_source"}"#,
        )
    );
}

/// Ручное белое: происхождение «рука», слежения нет, поколения директивы ещё нет.
#[test]
fn white_state_of_a_manual_white_names_the_manual_origin() {
    let mut record = sample::white_state();
    record.generation = None;
    record.cause = WhiteStateCause::OriginChanged;
    record.held = HeldWhiteRecord {
        kelvin: 3200.0,
        duv: -0.0125,
        origin: WhiteOriginRecord::Manual,
    };
    record.follow = WhiteFollowMode::Off;
    record.follow_speed_ms = None;
    record.transition = Some(TransitionKind::Immediate);
    record.request = None;
    assert_eq!(
        white_line(WhiteRecord::WhiteState(record)),
        concat!(
            r#"{"k":"white_state","cause":"origin_changed","#,
            r#""held":{"kelvin":3200.0,"duv":-0.0125,"origin":{"kind":"manual"}},"#,
            r#""follow":{"kind":"off"},"transition":{"kind":"immediate"},"resume_rule":"take_from_source"}"#,
        )
    );
}

#[test]
fn white_hint_line_is_exact_and_missing_values_are_not_written() {
    assert_eq!(
        white_line(WhiteRecord::WhiteHint(sample::white_hint(22))),
        concat!(
            r#"{"k":"white_hint","seq":22,"sensor_ns":22000,"color_gains":[2.0,1.0,1.0,1.5],"#,
            r#""neutral_point":[0.5,1.0,0.75]}"#,
        )
    );
    let mut bare = sample::white_hint(23);
    bare.color_gains = None;
    bare.neutral_point = None;
    assert_eq!(
        white_line(WhiteRecord::WhiteHint(bare)),
        r#"{"k":"white_hint","seq":23,"sensor_ns":23000}"#
    );
}

/// Имя источника длиннее ёмкости — ошибка сборки, а не молчаливая обрезка (иначе «phone» и «phone_extra» слились бы).
#[test]
fn a_source_name_longer_than_the_capacity_is_refused() {
    assert!(WhiteSourceName::new("phone").is_ok());
    let too_long = "n".repeat(frame_journal::record::WHITE_SOURCE_NAME_CAPACITY + 1);
    assert!(WhiteSourceName::new(&too_long).is_err());
}

#[test]
fn every_white_record_reads_back_unchanged() {
    let records = [
        WhiteRecord::WhiteFrame(sample::white_frame(1)),
        WhiteRecord::WhiteState(sample::white_state()),
        WhiteRecord::WhiteHint(sample::white_hint(2)),
    ];
    for record in records {
        assert_eq!(read_back(&white_line(record)), ThreeARecord::White(record));
    }
}

#[test]
fn focus_frame_line_is_exact_and_a_bare_frame_has_only_its_key() {
    assert_eq!(
        focus_line(FocusRecord::FocusFrame(sample::focus_frame(40))),
        concat!(
            r#"{"k":"focus_frame","seq":40,"sensor_ns":40000,"af_state":"active_scan","lens_state":"moving","#,
            r#""focus_distance_diopters":2.5,"trigger_request":7}"#,
        )
    );
    let mut bare = sample::focus_frame(41);
    bare.af_state = None;
    bare.lens_state = None;
    bare.focus_distance_diopters = None;
    bare.trigger_request = None;
    assert_eq!(
        focus_line(FocusRecord::FocusFrame(bare)),
        r#"{"k":"focus_frame","seq":41,"sensor_ns":41000}"#
    );
}

#[test]
fn focus_state_line_is_exact() {
    assert_eq!(
        focus_line(FocusRecord::FocusState(sample::focus_state())),
        concat!(
            r#"{"k":"focus_state","cause":"changed","plan":{"kind":"single_shot","request":7},"#,
            r#""capture_intent":"preview","progress":{"kind":"settled","request":7,"outcome":"focused"}}"#,
        )
    );
}

/// Повтор состояния (FR36): причина названа, а все варианты плана и прогресса имеют своё имя на проводе.
#[test]
fn focus_state_plans_and_progress_have_distinct_wire_forms() {
    let plans = [
        (FocusPlanRecord::FixedLens, json!({"kind": "fixed_lens"})),
        (FocusPlanRecord::Continuous, json!({"kind": "continuous"})),
        (
            FocusPlanRecord::Manual { distance_diopters: 0.5 },
            json!({"kind": "manual", "distance_diopters": 0.5}),
        ),
    ];
    for (plan, expected) in plans {
        assert_eq!(serde_json::to_value(plan).unwrap(), expected);
    }
    let progress = [
        (FocusProgressRecord::FixedLens, json!({"kind": "fixed_lens"})),
        (FocusProgressRecord::Manual, json!({"kind": "manual"})),
        (
            FocusProgressRecord::Continuous {
                af_state: Some(AfStateReading::PassiveFocused),
            },
            json!({"kind": "continuous", "af_state": "passive_focused"}),
        ),
        (
            FocusProgressRecord::Continuous { af_state: None },
            json!({"kind": "continuous"}),
        ),
        (
            FocusProgressRecord::Scanning { request: 3 },
            json!({"kind": "scanning", "request": 3}),
        ),
        (
            FocusProgressRecord::Settled {
                request: 3,
                outcome: FocusOutcomeKind::TriggerNotDelivered,
            },
            json!({"kind": "settled", "request": 3, "outcome": "trigger_not_delivered"}),
        ),
    ];
    for (state, expected) in progress {
        assert_eq!(serde_json::to_value(state).unwrap(), expected);
    }
    let mut repeat = sample::focus_state();
    repeat.cause = FocusStateCause::JournalFileStart;
    let line = focus_line(FocusRecord::FocusState(repeat));
    assert!(line.contains(r#""cause":"journal_file_start""#), "{line}");
}

#[test]
fn every_focus_record_reads_back_unchanged() {
    let records = [
        FocusRecord::FocusFrame(sample::focus_frame(1)),
        FocusRecord::FocusState(sample::focus_state()),
    ];
    for record in records {
        assert_eq!(read_back(&focus_line(record)), ThreeARecord::Focus(record));
    }
}
