//! Тесты отчёта и вердикта сцены: настоящие синтетические сцены читаются в факты, а факты — в нарушения по режимам.

use raw_series::scene::SceneEnding;

use super::super::raw_scene_findings::{SceneRead, read_scene};
use super::super::raw_scene_plan::{SkipKind, SkippedItem, SkippedSection};
use super::super::raw_scene_test_support::ScenesRoot;
use super::*;
use crate::input_journal::scene_check::{SceneInputsFindings, SnapshotVerdict};
use crate::scene_recording::SceneClosingReport;
use crate::video_budget_config::BudgetAcceptance;

fn plan_with(acceptance: BudgetAcceptance) -> VideoBudgetPlan {
    VideoBudgetPlan {
        acceptance,
        ..VideoBudgetPlan::default()
    }
}

fn facts() -> SceneRunFacts {
    SceneRunFacts {
        recorded_ms: 10_000,
        stop: Some(StopOrigin::PressedByScenario),
        actions: Vec::new(),
        warnings: Vec::new(),
        new_scene: None,
    }
}

fn passed_step() -> VideoUiStepRecord {
    VideoUiStepRecord {
        name: "raw_scene_record",
        passed: true,
        duration_ms: 10_000,
        detail: "ok".to_owned(),
    }
}

/// Отчёт по сцене `name` из каталога `root`, прочитанной настоящим читателем.
fn report_for(root: &ScenesRoot, name: &str, acceptance: BudgetAcceptance) -> RawSceneReport {
    report_with_closing(root, name, acceptance, None)
}

/// То же, но с итогом закрытия сцены от службы сцены (или без него).
fn report_with_closing(
    root: &ScenesRoot,
    name: &str,
    acceptance: BudgetAcceptance,
    closing: Option<SceneClosingReport>,
) -> RawSceneReport {
    report_with_inputs(root, name, acceptance, closing, None)
}

/// То же, с проверкой входов сцены от читателя входов (или без неё).
fn report_with_inputs(
    root: &ScenesRoot,
    name: &str,
    acceptance: BudgetAcceptance,
    closing: Option<SceneClosingReport>,
    inputs: Option<Result<SceneInputsFindings, String>>,
) -> RawSceneReport {
    let directory = root.path().join(name);
    let read = read_scene(&directory);
    build_report(ReportInput {
        plan: plan_with(acceptance),
        skipped: vec![SkippedItem::not_applicable(SkippedSection::ThreeAWindow, "нет окна")],
        facts: Some(facts()),
        inputs,
        lookup: SceneLookup::Found {
            scene: super::super::raw_scene_watch::NewScene {
                name: name.to_owned(),
                directory,
            },
            read,
        },
        full_result: Some(FullResultCost::between(&Default::default(), &Default::default())),
        hub_locks: Some(HubLockCost::between(&Default::default(), &Default::default())),
        hub_locks_secondary: None,
        closing,
        steps: vec![passed_step()],
        heat_start: None,
        heat_end: None,
        input_refusals: 0,
        early_error: None,
    })
}

/// Сцена с разгоном, закрытая остановкой: чистый прогон.
fn write_clean_scene(root: &ScenesRoot, name: &str) {
    use raw_series::scene::synthetic::{SyntheticAct, SyntheticScenePlan};
    let plan = SyntheticScenePlan {
        acts: vec![
            SyntheticAct::Frames(6),
            SyntheticAct::EndWarmUp,
            SyntheticAct::Frames(10),
        ],
        ..SyntheticScenePlan::plain(raw_series::scene::SceneId::new(name).expect("имя"), 0)
    };
    root.write_scene(name, plan);
}

#[test]
fn a_clean_closed_scene_passes_in_both_modes_and_carries_name_directory_and_facts() {
    let root = ScenesRoot::new("report-clean");
    write_clean_scene(&root, "clean");

    for acceptance in [BudgetAcceptance::MeasureOnly, BudgetAcceptance::Enforce] {
        let report = report_for(&root, "clean", acceptance);

        assert_eq!(report.violations, Vec::<String>::new(), "{acceptance:?}");
        assert_eq!(report.kind, "raw_scene");
        assert!(report.scene.closed);
        assert_eq!(report.scene.name.as_deref(), Some("clean"));
        assert!(
            report
                .scene
                .directory
                .as_deref()
                .is_some_and(|path| path.ends_with("/clean"))
        );
        let findings = report.findings.as_ref().expect("факты закрытой сцены");
        assert_eq!(findings.main.frames, 16);
        assert!(findings.warm_up.reached);
        assert!(report.cost.full_result.is_some());
        assert!(report.cost.hub_locks.is_some(), "замки хаба измерены, а не пропущены");
        assert_eq!(
            report.cost.not_captured.len(),
            3,
            "итога закрытия нет, сцена прочитана: три цены названы «не получено», а не нулями"
        );
        assert!(
            report
                .cost
                .not_captured
                .iter()
                .all(|item| item.why == SkipKind::NotCaptured)
        );
        assert!(
            report.cost.recorder.is_none(),
            "без итога закрытия цены рекордера нет, нулей тоже"
        );
        assert_eq!(report.skipped.len(), 1, "пропущенное планом сцены попало в отчёт");
    }
}

#[test]
fn a_scene_that_ended_not_by_plan_fails_only_in_enforce() {
    let root = ScenesRoot::new("report-unplanned");
    root.write_ending("space", 4, SceneEnding::OutOfSpace);

    let measure = report_for(&root, "space", BudgetAcceptance::MeasureOnly);
    let enforce = report_for(&root, "space", BudgetAcceptance::Enforce);

    assert!(
        measure.violations.is_empty(),
        "в measure_only исход — факт: {:?}",
        measure.violations
    );
    assert!(
        enforce
            .violations
            .iter()
            .any(|violation| violation.contains("не по плану") && violation.contains("OutOfSpace")),
        "{:?}",
        enforce.violations
    );
}

#[test]
fn a_size_limit_end_is_a_planned_end_even_in_enforce() {
    let root = ScenesRoot::new("report-size-limit");
    use raw_series::scene::synthetic::{SyntheticAct, SyntheticScenePlan};
    let plan = SyntheticScenePlan {
        acts: vec![
            SyntheticAct::Frames(3),
            SyntheticAct::EndWarmUp,
            SyntheticAct::Frames(3),
        ],
        ending: SceneEnding::SizeLimit,
        ..SyntheticScenePlan::plain(raw_series::scene::SceneId::new("limit").expect("имя"), 0)
    };
    root.write_scene("limit", plan);

    let report = report_for(&root, "limit", BudgetAcceptance::Enforce);

    assert_eq!(report.violations, Vec::<String>::new());
}

#[test]
fn a_scene_without_a_useful_part_fails_enforce_but_not_measure_only() {
    let root = ScenesRoot::new("report-short");
    root.write_plain("short", 5);

    let measure = report_for(&root, "short", BudgetAcceptance::MeasureOnly);
    let enforce = report_for(&root, "short", BudgetAcceptance::Enforce);

    assert!(measure.violations.is_empty(), "{:?}", measure.violations);
    assert!(
        enforce
            .violations
            .iter()
            .any(|violation| violation.contains("разгон не кончился"))
    );
}

#[test]
fn losses_of_the_camera_and_the_stream_change_are_facts_not_violations() {
    let root = ScenesRoot::new("report-facts");
    let truth = root.write_everything("everything");
    assert!(truth.warm_up_end.is_some());

    let report = report_for(&root, "everything", BudgetAcceptance::Enforce);

    let findings = report.findings.as_ref().expect("факты");
    assert_eq!(findings.losses.camera_lost_frames, 1);
    assert_eq!(findings.losses.discarded_on_stream_change, 2);
    assert!(findings.secondary.is_some(), "вторая камера записана");
    assert_eq!(
        report.violations,
        Vec::<String>::new(),
        "потеря камеры и смена объектива — не нарушения"
    );
    assert!(
        report.cost.orientation_rate_hz.is_some_and(|rate| rate > 1.0),
        "частота направления взята из гравитации"
    );
}

#[test]
fn an_unclosed_scene_is_reported_as_not_closed_with_the_reason_and_fails_in_both_modes() {
    let root = ScenesRoot::new("report-unclosed");
    let stranger = root.path().join("running");
    std::fs::create_dir_all(&stranger).expect("каталог");

    for acceptance in [BudgetAcceptance::MeasureOnly, BudgetAcceptance::Enforce] {
        let report = report_for(&root, "running", acceptance);

        assert!(!report.scene.closed, "{acceptance:?}");
        assert_eq!(
            report.scene.name.as_deref(),
            Some("running"),
            "имя остаётся: скрипт его не удалит по closed=false"
        );
        assert!(report.scene.not_closed_reason.is_some());
        assert!(report.findings.is_none());
        assert!(
            report
                .violations
                .iter()
                .any(|violation| violation.contains("не закрыта")),
            "{acceptance:?}: {:?}",
            report.violations
        );
    }
}

#[test]
fn no_new_directory_and_several_new_directories_leave_the_scene_unnamed() {
    let missing = build_report(ReportInput {
        plan: plan_with(BudgetAcceptance::MeasureOnly),
        skipped: Vec::new(),
        facts: None,
        inputs: None,
        lookup: SceneLookup::NotFound,
        full_result: None,
        hub_locks: None,
        hub_locks_secondary: None,
        closing: None,
        steps: vec![VideoUiStepRecord {
            name: "raw_scene_record",
            passed: false,
            duration_ms: 1,
            detail: "стоп".to_owned(),
        }],
        heat_start: None,
        heat_end: None,
        input_refusals: 2,
        early_error: Some("путь не взведён".to_owned()),
    });
    let ambiguous = build_report(ReportInput {
        plan: plan_with(BudgetAcceptance::MeasureOnly),
        skipped: Vec::new(),
        facts: Some(facts()),
        inputs: None,
        lookup: SceneLookup::Ambiguous(vec!["a".to_owned(), "b".to_owned()]),
        full_result: None,
        hub_locks: None,
        hub_locks_secondary: None,
        closing: None,
        steps: vec![passed_step()],
        heat_start: None,
        heat_end: None,
        input_refusals: 0,
        early_error: None,
    });

    assert_eq!(missing.scene.name, None);
    assert!(!missing.scene.closed);
    assert_eq!(missing.input_refusals, 2);
    assert!(
        missing
            .violations
            .iter()
            .any(|violation| violation.contains("путь не взведён")),
        "{:?}",
        missing.violations
    );
    assert!(
        missing
            .violations
            .iter()
            .any(|violation| violation.contains("шаг raw_scene_record не пройден"))
    );
    assert!(
        missing.warnings.iter().any(|warning| warning.contains("недоступны")),
        "нет движка — названо"
    );
    assert_eq!(ambiguous.scene.name, None, "ни одну из двух нельзя назвать своей");
    assert!(
        ambiguous
            .scene
            .not_closed_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("a, b"))
    );
    assert!(!ambiguous.violations.is_empty());
}

#[test]
fn the_report_serializes_to_the_shape_the_pc_script_reads() {
    let root = ScenesRoot::new("report-json");
    write_clean_scene(&root, "json");
    let report = report_for(&root, "json", BudgetAcceptance::MeasureOnly);

    let json = serde_json::to_value(&report).expect("сериализуется");

    assert_eq!(json["kind"], "raw_scene");
    assert_eq!(json["scene"]["closed"], true);
    assert_eq!(json["scene"]["name"], "json");
    assert_eq!(json["findings"]["ending"]["kind"], "stopped");
    assert_eq!(json["findings"]["main"]["frames"], 16);
    assert_eq!(json["recording"]["stop"], "pressed_by_scenario");
    assert_eq!(
        json["cost"]["full_result"]["window"],
        "from_screen_settled_to_scene_read"
    );
    assert!(json["violations"].as_array().is_some_and(Vec::is_empty));
    let size = serde_json::to_string(&json).expect("строка").len();
    assert!(
        size < 32 * 1024,
        "отчёт обязан помещаться в предел строки результата: {size} байт"
    );
}

#[test]
fn free_text_of_the_findings_is_bounded_so_the_row_still_fits() {
    use super::super::raw_scene_findings::{EndingFacts, EndingKind};
    let root = ScenesRoot::new("report-bounded");
    write_clean_scene(&root, "bounded");
    let directory = root.path().join("bounded");
    let SceneRead::Closed(mut findings) = read_scene(&directory) else {
        panic!("сцена закрыта")
    };
    findings.ending = EndingFacts {
        kind: EndingKind::WriteFailed,
        detail: Some("д".repeat(5_000)),
    };
    findings.reader_warnings = (0..40)
        .map(|number| format!("предупреждение {number}: {}", "ж".repeat(2_000)))
        .collect();

    let report = build_report(ReportInput {
        plan: plan_with(BudgetAcceptance::Enforce),
        skipped: Vec::new(),
        facts: Some(facts()),
        inputs: None,
        lookup: SceneLookup::Found {
            scene: super::super::raw_scene_watch::NewScene {
                name: "bounded".to_owned(),
                directory,
            },
            read: SceneRead::Closed(findings),
        },
        full_result: None,
        hub_locks: None,
        hub_locks_secondary: None,
        closing: None,
        steps: vec![passed_step()],
        heat_start: None,
        heat_end: None,
        input_refusals: 0,
        early_error: None,
    });

    let findings = report.findings.as_ref().expect("факты");
    assert!(
        findings
            .ending
            .detail
            .as_deref()
            .is_some_and(|detail| detail.chars().count() <= 401)
    );
    assert_eq!(
        findings.reader_warnings.len(),
        6,
        "пять предупреждений и строка «ещё N»"
    );
    assert!(
        findings.reader_warnings[5].contains("35"),
        "{:?}",
        findings.reader_warnings[5]
    );
    let size = serde_json::to_string(&report).expect("строка").len();
    assert!(
        size < 32 * 1024,
        "отчёт с длинными текстами обязан помещаться в строку результата: {size} байт"
    );
}

/// Итог закрытия сцены с замерами фаз и датчиками.
fn closing_with_costs(scene_id: &str) -> SceneClosingReport {
    use raw_series_recorder::{
        GateStatus, PhaseSummary, RecorderCosts, RecorderCounters, RecorderRunReport, ScenePhase, SceneSnapshot,
        WriterCosts,
    };
    use std::time::Duration;

    use crate::scene_recording::{RecorderClosing, SummaryOutcome};
    let phase = |millis: u64| PhaseSummary {
        count: 10,
        p50: Duration::from_millis(millis),
        p95: Duration::from_millis(millis),
        max: Duration::from_millis(millis),
        total: Duration::from_millis(millis * 10),
    };
    let snapshot = SceneSnapshot {
        phase: ScenePhase::Ended,
        gate: GateStatus::Closed,
        main: Default::default(),
        secondary: None,
        capacity: raw_series::scene::SceneCapacity {
            limit_bytes: 1,
            used_bytes: 0,
        },
        useful_remaining: None,
        warm_up_end: None,
        ending: Some(SceneEnding::Stopped),
        counters: RecorderCounters::default(),
    };
    SceneClosingReport {
        scene_id: scene_id.to_owned(),
        end_reason: camera_screen::RawSceneEndReason::Stopped,
        ending: Some(SceneEnding::Stopped),
        recorder: RecorderClosing::Stopped {
            snapshot: Box::new(snapshot),
            run: Box::new(RecorderRunReport {
                costs: RecorderCosts {
                    writer: WriterCosts {
                        frame_bytes_to_storage: Some(phase(14)),
                        frame_other_work: Some(phase(2)),
                        ..WriterCosts::default()
                    },
                    ..RecorderCosts::default()
                },
                sensors: Vec::new(),
            }),
        },
        summary: SummaryOutcome::Written(Default::default()),
        stop_duration: Duration::from_millis(20),
        finish_duration: Duration::from_millis(300),
    }
}

#[test]
fn the_closing_report_puts_the_recorder_cost_into_the_report_and_removes_what_it_captured_from_not_captured() {
    let root = ScenesRoot::new("report-with-closing");
    write_clean_scene(&root, "clean");

    let report = report_with_closing(
        &root,
        "clean",
        BudgetAcceptance::Enforce,
        Some(closing_with_costs("clean")),
    );

    let recorder = report.cost.recorder.as_ref().expect("цена рекордера в отчёте");
    assert_eq!(
        recorder
            .stages
            .writer
            .frame_bytes_to_storage
            .expect("накопитель")
            .p50_ms,
        14.0
    );
    assert_eq!(recorder.stages.writer.frame_other_work.expect("остаток").p50_ms, 2.0);
    assert_eq!(recorder.finish_ms, 300.0);
    assert!(
        report.cost.not_captured.is_empty(),
        "итог закрытия есть и сцена прочитана: не получено ничего, а не «четыре недоступных»: {:?}",
        report.cost.not_captured
    );
    assert!(report.violations.is_empty(), "{:?}", report.violations);
}

#[test]
fn a_lost_recorder_is_a_warning_and_its_costs_stay_not_captured() {
    use crate::scene_recording::RecorderClosing;
    let root = ScenesRoot::new("report-writer-lost");
    write_clean_scene(&root, "clean");
    let mut closing = closing_with_costs("clean");
    closing.recorder = RecorderClosing::WriterLost;

    let report = report_with_closing(&root, "clean", BudgetAcceptance::MeasureOnly, Some(closing));

    assert!(report.cost.recorder.is_none());
    assert_eq!(report.cost.not_captured.len(), 3);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("рекордер сцены потерян")),
        "{:?}",
        report.warnings
    );
}

fn inputs_with_problem(problem: &str) -> SceneInputsFindings {
    SceneInputsFindings {
        journal_schema: Some(3),
        input_lines: 10,
        inputs_by_kind: Default::default(),
        missing_ordinals: 0,
        repeated_at_file_start: Default::default(),
        settings_snapshot: SnapshotVerdict::NothingToCompare,
        versions_present: true,
        stabilizer_deliveries_on_scene_frames: 0,
        main_stream_frames: 16,
        problems: vec![problem.to_owned()],
    }
}

#[test]
fn input_problems_fail_the_enforced_run_and_only_show_in_the_measured_one() {
    let root = ScenesRoot::new("report-inputs");
    write_clean_scene(&root, "inputs");
    let problem = "в сквозных номерах журнала есть дыры";

    let enforced = report_with_inputs(
        &root,
        "inputs",
        BudgetAcceptance::Enforce,
        None,
        Some(Ok(inputs_with_problem(problem))),
    );
    let measured = report_with_inputs(
        &root,
        "inputs",
        BudgetAcceptance::MeasureOnly,
        None,
        Some(Ok(inputs_with_problem(problem))),
    );

    assert!(
        enforced
            .violations
            .iter()
            .any(|violation| violation == &format!("входы сцены: {problem}")),
        "{:?}",
        enforced.violations
    );
    assert!(measured.violations.is_empty(), "{:?}", measured.violations);
    let json = serde_json::to_value(&measured).expect("сериализуется");
    assert_eq!(
        json["inputs"]["problems"][0], problem,
        "проблемы входов видны в отчёте и без приёмки"
    );
}

#[test]
fn a_closed_scene_the_inputs_reader_could_not_open_is_a_violation_when_enforced() {
    let root = ScenesRoot::new("report-inputs-error");
    write_clean_scene(&root, "inputs-error");

    let report = report_with_inputs(
        &root,
        "inputs-error",
        BudgetAcceptance::Enforce,
        None,
        Some(Err("сцена не открылась читателем входов: нет манифеста".to_owned())),
    );

    let measured = report_with_inputs(
        &root,
        "inputs-error",
        BudgetAcceptance::MeasureOnly,
        None,
        Some(Err("сцена не открылась читателем входов: нет манифеста".to_owned())),
    );

    assert!(report.inputs.is_none());
    assert!(
        report
            .violations
            .iter()
            .any(|violation| violation.contains("не открылась читателем входов")),
        "{:?}",
        report.violations
    );
    assert!(measured.violations.is_empty(), "{:?}", measured.violations);
}
