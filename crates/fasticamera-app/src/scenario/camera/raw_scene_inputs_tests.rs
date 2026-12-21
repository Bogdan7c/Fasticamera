//! Тесты проверки входов на телефоне: перевод плана в ожидания, ограничение текста и чтение настоящей сцены без
//! настоящего журнала. Положительный путь (сцена с полными входами) — в сквозных тестах конвейера
//! (`tests/scene_recording_service/inputs.rs`): журнал приложения настоящей службой писать здесь нечем.

use frame_journal::record::InputKind;

use super::super::raw_scene_inputs_plan::{InputsExpectations, input_kinds_of};
use super::super::raw_scene_test_support::ScenesRoot;
use super::*;
use crate::input_journal::scene_check::StabilizerDeliveryExpectation;
use crate::video_budget_config::{BudgetAction, BudgetStabilization, VideoBudgetPlan};

fn plan_of(during: &[BudgetAction], before: &[BudgetAction], stabilization: BudgetStabilization) -> VideoBudgetPlan {
    VideoBudgetPlan {
        actions: during.to_vec(),
        actions_before_recording: before.to_vec(),
        stabilization,
        ..VideoBudgetPlan::default()
    }
}

#[test]
fn plan_actions_become_expected_input_kinds_before_and_during_the_scene() {
    let plan = plan_of(
        &[BudgetAction::FlipFront],
        &[BudgetAction::Zoom],
        BudgetStabilization::Standard,
    );
    let expectations = InputsExpectations::of(&plan).to_scene_expectations();

    assert_eq!(expectations.actions_during_scene.len(), 1);
    assert_eq!(expectations.actions_during_scene[0].label, "FlipFront");
    assert_eq!(expectations.actions_during_scene[0].kinds, &[InputKind::LensIntent]);
    assert_eq!(expectations.actions_before_scene.len(), 1);
    assert_eq!(expectations.actions_before_scene[0].kinds, &[InputKind::LensIntent]);
    assert_eq!(
        expectations.stabilizer,
        StabilizerDeliveryExpectation::OnEveryAcceptedFrame
    );
}

#[test]
fn a_switched_off_stabilizer_expects_no_deliveries() {
    let plan = plan_of(&[], &[], BudgetStabilization::Off);
    let expectations = InputsExpectations::of(&plan).to_scene_expectations();
    assert_eq!(expectations.stabilizer, StabilizerDeliveryExpectation::NotExpected);
}

#[test]
fn every_plan_action_names_at_least_one_input_kind() {
    // Действие без вида записи проверка не увидела бы: новое действие плана обязано назвать, чем оно отзывается.
    for action in [
        BudgetAction::PauseResume,
        BudgetAction::Still,
        BudgetAction::Zoom,
        BudgetAction::FlipFront,
        BudgetAction::LensTap,
        BudgetAction::LensPinch,
        BudgetAction::MeteringTap,
        BudgetAction::LockHold,
        BudgetAction::LockRelease,
        BudgetAction::EvShift,
        BudgetAction::EvReset,
        BudgetAction::ManualExposure,
        BudgetAction::AutoExposure,
        BudgetAction::WhitePhone,
        BudgetAction::WhiteAuto,
        BudgetAction::WhiteManual,
    ] {
        assert!(
            !input_kinds_of(action).is_empty(),
            "{action:?} не называет видов записей"
        );
    }
}

#[test]
fn a_scene_with_a_stub_journal_is_reported_with_every_missing_piece_named() {
    let root = ScenesRoot::new("inputs-stub-journal");
    root.write_plain("stub-journal", 20);
    let plan = plan_of(&[], &[], BudgetStabilization::Off);

    let findings = read_scene_inputs(&root.path().join("stub-journal"), &InputsExpectations::of(&plan))
        .expect("синтетическая сцена открывается читателем входов");

    assert!(
        findings.journal_schema.is_none(),
        "журнал-заглушка не должен читаться как схема 3"
    );
    assert!(
        findings.problems.iter().any(|problem| problem.contains("журнал")),
        "нарушение должно назвать журнал: {:?}",
        findings.problems
    );
    // Синтетическая сцена пишет свой config-versions? Нет: части versions у заглушки нет, и это названо.
    assert!(
        findings.problems.iter().any(|problem| problem.contains("versions")),
        "{:?}",
        findings.problems
    );
    assert!(!findings.versions_present);
}

#[test]
fn a_directory_that_is_not_a_scene_is_an_error_not_an_empty_finding() {
    let root = ScenesRoot::new("inputs-not-a-scene");
    let empty = root.path().join("nothing-here");
    std::fs::create_dir_all(&empty).expect("каталог создаётся");
    let plan = plan_of(&[], &[], BudgetStabilization::Off);

    let error = read_scene_inputs(&empty, &InputsExpectations::of(&plan)).expect_err("не сцена");

    assert!(error.contains("не открылась"), "{error}");
}

#[test]
fn the_problem_list_is_bounded_with_the_rest_counted() {
    let many: Vec<String> = (0..40).map(|index| format!("нарушение {index}")).collect();
    let findings = SceneInputsFindings {
        journal_schema: Some(3),
        input_lines: 1,
        inputs_by_kind: Default::default(),
        missing_ordinals: 0,
        repeated_at_file_start: Default::default(),
        settings_snapshot: crate::input_journal::scene_check::SnapshotVerdict::Missing,
        versions_present: false,
        stabilizer_deliveries_on_scene_frames: 0,
        main_stream_frames: 0,
        problems: many,
    };

    let bounded = bounded(findings);

    assert_eq!(bounded.problems.len(), MAX_REPORTED_PROBLEMS + 1);
    assert_eq!(bounded.problems[0], "нарушение 0");
    assert!(
        bounded.problems.last().is_some_and(|last| last.contains("28")),
        "последняя строка называет счёт остатка: {:?}",
        bounded.problems.last()
    );
}

/// Входы маленького журнала схемы 3 из строк `lines` (без заголовка).
fn inputs_of(lines: &[&str]) -> Vec<frame_journal::input_reader::JournalInput> {
    let text = format!("{{\"k\":\"header\",\"schema\":3}}\n{}\n", lines.join("\n"));
    match frame_journal::input_reader::parse_journal_inputs(&text).expect("журнал разбирается") {
        frame_journal::input_reader::JournalInputs::Available { lines, .. } => {
            lines.into_iter().map(|line| line.input).collect()
        }
        other => panic!("ждали входы: {other:?}"),
    }
}

#[test]
fn a_default_valued_repeat_does_not_prove_an_action_done_before_the_scene() {
    use super::super::raw_scene_inputs_plan::standing_evidence_of;

    // Движок повторяет EV, ручную экспозицию и точку замера в каждом файле, в том числе значением по умолчанию:
    // такой повтор не доказывает, что действие до записи дошло до движка.
    let defaults = inputs_of(&[
        r#"{"t":1,"n":1,"k":"action","action":"exposure_bias","ev":0.0,"cause":"journal_file_start"}"#,
        r#"{"t":1,"n":2,"k":"action","action":"manual_exposure","iso":{"mode":"auto"},"shutter_ns":{"mode":"auto"},"cause":"journal_file_start"}"#,
        r#"{"t":1,"n":3,"k":"action","action":"metering_point_reset","cause":"journal_file_start"}"#,
    ]);
    for action in [
        BudgetAction::EvShift,
        BudgetAction::ManualExposure,
        BudgetAction::MeteringTap,
        BudgetAction::LockHold,
    ] {
        let evidence = standing_evidence_of(action);
        assert!(
            !defaults.iter().any(|input| evidence.shown_by(input)),
            "{action:?}: значение по умолчанию засчитано как след действия"
        );
    }

    // Те же повторы со значениями, которые оставляют действия, — доказательство.
    let changed = inputs_of(&[
        r#"{"t":1,"n":1,"k":"action","action":"exposure_bias","ev":1.0,"cause":"journal_file_start"}"#,
        r#"{"t":1,"n":2,"k":"action","action":"manual_exposure","iso":{"mode":"manual","value":400},"shutter_ns":{"mode":"auto"},"cause":"journal_file_start"}"#,
        r#"{"t":1,"n":3,"k":"action","action":"metering_point","request":7,"rect":[0.4,0.4,0.2,0.2],"lock":"locked","cause":"journal_file_start"}"#,
    ]);
    for action in [
        BudgetAction::EvShift,
        BudgetAction::ManualExposure,
        BudgetAction::MeteringTap,
        BudgetAction::LockHold,
    ] {
        let evidence = standing_evidence_of(action);
        assert!(
            changed.iter().any(|input| evidence.shown_by(input)),
            "{action:?}: след действия не засчитан"
        );
    }
    // Автоматическая экспозиция и снятый замок узнаются по значению по умолчанию — это и есть их состояние.
    assert!(
        defaults
            .iter()
            .any(|input| standing_evidence_of(BudgetAction::AutoExposure).shown_by(input))
    );
    assert!(
        defaults
            .iter()
            .any(|input| standing_evidence_of(BudgetAction::LockRelease).shown_by(input))
    );
}
