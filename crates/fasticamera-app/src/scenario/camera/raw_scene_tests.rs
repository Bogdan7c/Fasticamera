//! Тесты сборки прогона сцены: очередь шагов по плану и поиск сцены в каталоге после прогона.

use super::super::raw_scene_test_support::ScenesRoot;
use super::*;
use crate::scenario::camera::raw_scene_findings::SceneRead;
use crate::scenario::camera::raw_scene_record::StopOrigin;
use crate::scene_recording::RawSceneSection;

fn names(plan: &VideoBudgetPlan) -> Vec<&'static str> {
    let root = ScenesRoot::new("run-steps");
    let scene_plan = SceneRunPlan::of(plan, &RawSceneSection::default()).expect("план годится");
    let watch = SceneDirectoryWatch::begin(root.path()).expect("каталог");
    build_steps(plan, scene_plan, watch, &SceneRunSlot::default())
        .iter()
        .map(|step| step.name())
        .collect()
}

#[test]
fn a_plain_plan_runs_the_same_setup_as_video_and_records_a_scene_instead_of_a_clip() {
    assert_eq!(
        names(&VideoBudgetPlan::default()),
        [
            "enter_video_mode",
            "plan_format",
            "plan_stabilization",
            "raw_scene_record"
        ]
    );
}

#[test]
fn a_dual_cam_plan_brackets_the_scene_with_dual_cam_on_and_off() {
    let plan = VideoBudgetPlan {
        dual_cam: true,
        ..VideoBudgetPlan::default()
    };

    assert_eq!(
        names(&plan),
        [
            "enter_video_mode",
            "plan_format",
            "plan_stabilization",
            "plan_dual_cam_on",
            "raw_scene_record",
            "plan_dual_cam_off"
        ]
    );
}

fn facts_naming(scene: Option<NewScene>) -> SceneRunFacts {
    SceneRunFacts {
        recorded_ms: 1,
        stop: Some(StopOrigin::PressedByScenario),
        actions: Vec::new(),
        warnings: Vec::new(),
        new_scene: scene,
    }
}

#[test]
fn the_scene_named_by_the_step_is_read_and_reported_closed() {
    let root = ScenesRoot::new("run-lookup-named");
    let watch = SceneDirectoryWatch::begin(root.path()).expect("каталог");
    root.write_plain("named", 3);
    let scene = NewScene {
        name: "named".to_owned(),
        directory: root.path().join("named"),
    };

    let lookup = lookup_scene(Some(&facts_naming(Some(scene.clone()))), &watch);

    let SceneLookup::Found { scene: found, read } = lookup else {
        panic!("сцена должна найтись")
    };
    assert_eq!(found, scene);
    assert!(matches!(read, SceneRead::Closed(findings) if findings.main.frames == 3));
}

#[test]
fn when_the_step_failed_early_an_abandoned_scene_is_still_found_and_reported_as_not_closed() {
    let root = ScenesRoot::new("run-lookup-abandoned");
    let watch = SceneDirectoryWatch::begin(root.path()).expect("каталог");
    // Папка сцены есть, манифеста нет: идущая или оборванная сцена.
    std::fs::create_dir_all(root.path().join("running")).expect("папка");

    let lookup = lookup_scene(None, &watch);

    let SceneLookup::Found { scene, read } = lookup else {
        panic!("папка должна найтись")
    };
    assert_eq!(scene.name, "running");
    assert!(
        matches!(read, SceneRead::NotClosed { .. }),
        "оборванную сцену закрытой объявлять нельзя"
    );
}

#[test]
fn no_directory_and_several_directories_are_named_as_such() {
    let root = ScenesRoot::new("run-lookup-none");
    let watch = SceneDirectoryWatch::begin(root.path()).expect("каталог");

    assert_eq!(lookup_scene(None, &watch), SceneLookup::NotFound);
    root.write_plain("a", 2);
    root.write_plain("b", 2);

    assert_eq!(
        lookup_scene(None, &watch),
        SceneLookup::Ambiguous(vec!["a".to_owned(), "b".to_owned()])
    );
}

/// Рабочий пример из шапки `scripts/device-smoke.sh`: JSON плана между одинарными кавычками после `--video-budget-plan`
/// в строке, где есть `--raw-scene on`.
fn plan_json_of_the_script_example() -> String {
    let script_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/device-smoke.sh");
    let script = std::fs::read_to_string(&script_path).expect("скрипт читается");
    let line = script
        .lines()
        .find(|line| line.contains("--raw-scene on --keep-captures --video-budget-plan"))
        .expect("в шапке есть рабочая команда со сценой")
        .to_owned();
    let (_, after_flag) = line
        .split_once("--video-budget-plan '")
        .expect("в команде есть план в одинарных кавычках");
    let (json, _) = after_flag.split_once('\'').expect("план закрыт одинарной кавычкой");
    json.to_owned()
}

#[test]
fn the_example_command_from_the_script_header_is_a_plan_the_app_accepts_and_a_scene_can_run() {
    let json = plan_json_of_the_script_example();
    let config = crate::runtime_config::RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","camera":{{"scenarios":{{"video_budget":{json}}}}}}}"#
    ))
    .expect("приложение принимает план из примера");
    let plan = &config.camera().scenarios.video_budget;

    let scene_plan = SceneRunPlan::of(plan, &RawSceneSection::default()).expect("план из примера годится для сцены");

    assert_eq!(plan.duration_ms, 10_000, "{json}");
    assert_eq!(scene_plan.actions, [crate::video_budget_config::BudgetAction::Zoom]);
    assert_eq!(scene_plan.duration, std::time::Duration::from_millis(10_000));
}

#[test]
fn a_plan_with_a_still_from_the_example_family_is_refused_for_a_scene_with_the_explicit_message() {
    let json = plan_json_of_the_script_example().replace("\"zoom\"", "\"zoom\",\"still\"");
    let config = crate::runtime_config::RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","camera":{{"scenarios":{{"video_budget":{json}}}}}}}"#
    ))
    .expect("сам по себе план верен: still допустим в видео");

    let error = SceneRunPlan::of(&config.camera().scenarios.video_budget, &RawSceneSection::default())
        .expect_err("still в сцене — ошибка плана");

    assert!(error.to_string().contains("FR90"), "{error}");
}

#[test]
fn actions_before_the_scene_run_after_the_setup_and_before_the_scene_is_recorded() {
    let plan = VideoBudgetPlan {
        actions_before_recording: vec![crate::video_budget_config::BudgetAction::Zoom],
        ..VideoBudgetPlan::default()
    };

    assert_eq!(
        names(&plan),
        [
            "enter_video_mode",
            "plan_format",
            "plan_stabilization",
            "before_recording_actions",
            "raw_scene_record"
        ]
    );
}

#[test]
fn a_scene_takes_the_engine_slice_every_tick_only_when_the_plan_has_camera_control() {
    use crate::video_budget_config::BudgetAction;

    // Без действий 3A срез не снимается: сцена идёт, как прежде, без лишней работы на такте.
    let lens_only = VideoBudgetPlan {
        actions: vec![BudgetAction::LensPinch, BudgetAction::Zoom],
        ..VideoBudgetPlan::default()
    };
    assert_eq!(scene_measure_capture(&lens_only), MeasureCapture::Skip);

    // Действие 3A во время сцены: без среза движка его подтверждение не пришло бы никогда.
    let control_during = VideoBudgetPlan {
        actions: vec![BudgetAction::LensTap, BudgetAction::MeteringTap],
        ..VideoBudgetPlan::default()
    };
    assert_eq!(scene_measure_capture(&control_during), MeasureCapture::EveryTick);

    // Действие 3A только до записи: срез нужен уже на шаге до нажатия Record.
    let control_before = VideoBudgetPlan {
        actions_before_recording: vec![BudgetAction::WhiteManual],
        ..VideoBudgetPlan::default()
    };
    assert_eq!(scene_measure_capture(&control_before), MeasureCapture::EveryTick);
}
