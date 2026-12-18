//! Тесты плана сцены: что нажатие снимет, какие действия разрешены и что названо пропущенным.

use render_loop::viewfinder::SuppressibleGpuWork;

use super::*;

fn plan_with(actions: &[BudgetAction]) -> VideoBudgetPlan {
    VideoBudgetPlan {
        duration_ms: 20_000,
        actions: actions.to_vec(),
        ..VideoBudgetPlan::default()
    }
}

#[test]
fn a_disabled_switch_keeps_the_video_run_even_for_a_plan_a_scene_would_refuse() {
    // `still` в видео — обычное действие: выключенная сцена его не трогает.
    let plan = plan_with(&[BudgetAction::Still]);

    assert_eq!(choose_run_mode(RawSceneSwitch::Off, &plan), Ok(RunMode::Video));
}

#[test]
fn an_enabled_switch_turns_a_good_plan_into_a_scene_run_with_the_parsed_plan() {
    let plan = plan_with(&[BudgetAction::Zoom]);

    let mode = choose_run_mode(RawSceneSwitch::On, &plan).expect("план годится");

    let RunMode::RawScene(scene) = mode else {
        panic!("тумблер включён: ждали режим сцены")
    };
    assert_eq!(scene.actions, [BudgetAction::Zoom]);
    assert_eq!(scene.duration, Duration::from_millis(20_000));
}

#[test]
fn an_enabled_switch_with_a_still_is_refused_before_any_step_with_the_explicit_error() {
    let plan = plan_with(&[BudgetAction::Zoom, BudgetAction::Still]);

    assert_eq!(
        choose_run_mode(RawSceneSwitch::On, &plan),
        Err(ScenePlanError::StillButtonHidden)
    );
}

#[test]
fn a_still_in_the_plan_is_a_plan_error_that_quotes_the_decision() {
    let error = SceneRunPlan::of(&plan_with(&[BudgetAction::Zoom, BudgetAction::Still])).unwrap_err();

    assert_eq!(error, ScenePlanError::StillButtonHidden);
    let text = error.to_string();
    assert!(text.contains("still"), "{text}");
    assert!(text.contains("FR90"), "{text}");
}

#[test]
fn a_pause_in_the_plan_is_a_plan_error_before_any_step_that_quotes_the_decision() {
    let plan = plan_with(&[BudgetAction::Zoom, BudgetAction::PauseResume]);

    assert_eq!(
        choose_run_mode(RawSceneSwitch::On, &plan),
        Err(ScenePlanError::PauseButtonHidden)
    );
    let text = ScenePlanError::PauseButtonHidden.to_string();
    assert!(text.contains("pause_resume"), "{text}");
    assert!(text.contains("FR92"), "{text}");
    // Выключенная сцена — обычное видео: там пауза работает как прежде.
    assert_eq!(choose_run_mode(RawSceneSwitch::Off, &plan), Ok(RunMode::Video));
}

#[test]
fn zoom_and_flip_are_allowed_and_keep_their_order() {
    let actions = [BudgetAction::Zoom, BudgetAction::FlipFront];

    let scene = SceneRunPlan::of(&plan_with(&actions)).expect("план годится");

    assert_eq!(scene.actions, actions);
    assert_eq!(scene.duration, Duration::from_millis(20_000));
}

#[test]
fn every_camera_control_action_is_refused_by_name() {
    for action in [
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
        // Парные действия в плане не проверяются здесь (это работа `VideoBudgetPlan::validate`), поэтому
        // одиночное действие даёт именно отказ сцены, а не ошибку пары.
        let error = SceneRunPlan::of(&plan_with(&[action])).unwrap_err();

        assert_eq!(error, ScenePlanError::ActionNotForScene { action }, "{action:?}");
        assert!(error.to_string().contains(&format!("{action:?}")));
    }
}

#[test]
fn a_plain_plan_names_the_parts_a_scene_does_not_measure_and_no_mask_when_none_was_asked() {
    let scene = SceneRunPlan::of(&VideoBudgetPlan::default()).expect("годится");
    let sections: Vec<SkippedSection> = scene.skipped.iter().map(|item| item.section).collect();

    assert_eq!(
        sections,
        [
            SkippedSection::VideoPathTimingWindow,
            SkippedSection::ThreeAWindow,
            SkippedSection::StabilizerAndDenoiserWindows
        ]
    );
    assert!(
        scene
            .skipped
            .iter()
            .all(|item| item.why == SkipKind::NotApplicableToScene),
        "здесь пропущено только то, чего у сцены нет"
    );
}

#[test]
fn a_gpu_suppression_mask_in_the_plan_is_reported_as_not_applied() {
    let plan = VideoBudgetPlan {
        gpu_work_suppression: vec![SuppressibleGpuWork::ColorScopes],
        ..VideoBudgetPlan::default()
    };

    let scene = SceneRunPlan::of(&plan).expect("годится");

    let item = scene
        .skipped
        .iter()
        .find(|item| item.section == SkippedSection::GpuWorkSuppression)
        .expect("маска названа пропущенной");
    assert!(item.detail.contains("не применялась"), "{}", item.detail);
}

#[test]
fn skipped_items_serialize_with_snake_case_names_the_scripts_read() {
    let item = SkippedItem::not_captured(SkippedSection::RecorderCounters, "итога закрытия нет");

    let json = serde_json::to_value(item).expect("сериализуется");

    assert_eq!(json["section"], "recorder_counters");
    assert_eq!(json["why"], "not_captured");
    assert_eq!(json["detail"], "итога закрытия нет");
}
