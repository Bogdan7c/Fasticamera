//! Тесты плана сцены: что нажатие снимет, какие действия разрешены и что названо пропущенным.

use render_loop::viewfinder::SuppressibleGpuWork;

use super::*;
use crate::video_budget_config::BudgetFps;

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

    assert_eq!(
        choose_run_mode(RawSceneSwitch::Off, &plan, &RawSceneSection::default()),
        Ok(RunMode::Video)
    );
}

#[test]
fn an_enabled_switch_turns_a_good_plan_into_a_scene_run_with_the_parsed_plan() {
    let plan = plan_with(&[BudgetAction::Zoom]);

    let mode = choose_run_mode(RawSceneSwitch::On, &plan, &RawSceneSection::default()).expect("план годится");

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
        choose_run_mode(RawSceneSwitch::On, &plan, &RawSceneSection::default()),
        Err(ScenePlanError::StillButtonHidden)
    );
}

#[test]
fn a_still_in_the_plan_is_a_plan_error_that_quotes_the_decision() {
    let error = SceneRunPlan::of(
        &plan_with(&[BudgetAction::Zoom, BudgetAction::Still]),
        &RawSceneSection::default(),
    )
    .unwrap_err();

    assert_eq!(error, ScenePlanError::StillButtonHidden);
    let text = error.to_string();
    assert!(text.contains("still"), "{text}");
    assert!(text.contains("FR90"), "{text}");
}

#[test]
fn a_pause_in_the_plan_is_a_plan_error_before_any_step_that_quotes_the_decision() {
    let plan = plan_with(&[BudgetAction::Zoom, BudgetAction::PauseResume]);

    assert_eq!(
        choose_run_mode(RawSceneSwitch::On, &plan, &RawSceneSection::default()),
        Err(ScenePlanError::PauseButtonHidden)
    );
    let text = ScenePlanError::PauseButtonHidden.to_string();
    assert!(text.contains("pause_resume"), "{text}");
    assert!(text.contains("FR92"), "{text}");
    // Выключенная сцена — обычное видео: там пауза работает как прежде.
    assert_eq!(
        choose_run_mode(RawSceneSwitch::Off, &plan, &RawSceneSection::default()),
        Ok(RunMode::Video)
    );
}

#[test]
fn zoom_flip_and_lens_changes_are_allowed_and_keep_their_order() {
    let actions = [
        BudgetAction::LensPinch,
        BudgetAction::Zoom,
        BudgetAction::FlipFront,
        BudgetAction::LensTap,
    ];

    let scene = SceneRunPlan::of(&plan_with(&actions), &RawSceneSection::default()).expect("план годится");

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
        let error = SceneRunPlan::of(&plan_with(&[action]), &RawSceneSection::default()).unwrap_err();

        assert_eq!(error, ScenePlanError::ActionNotForScene { action }, "{action:?}");
        assert!(error.to_string().contains(&format!("{action:?}")));
    }
}

#[test]
fn a_plain_plan_names_the_parts_a_scene_does_not_measure_and_no_mask_when_none_was_asked() {
    let scene = SceneRunPlan::of(&VideoBudgetPlan::default(), &RawSceneSection::default()).expect("годится");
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

    let scene = SceneRunPlan::of(&plan, &RawSceneSection::default()).expect("годится");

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

#[test]
fn a_dual_cam_flip_is_a_scene_check_and_waits_until_the_second_camera_counts_as_gone() {
    let plan = VideoBudgetPlan {
        dual_cam: true,
        ..plan_with(&[BudgetAction::FlipFront])
    };

    let scene = SceneRunPlan::of(&plan, &RawSceneSection::default()).expect("сцена этот случай проверяет");
    let recorder = raw_series_recorder::SceneRecorderConfig::default();
    assert!(
        scene.action_rules.front_hold > recorder.stream_resume_timeout(),
        "фронтальная держится {:?}, а вторая камера считается ушедшей через {:?}",
        scene.action_rules.front_hold,
        recorder.stream_resume_timeout()
    );
    assert_eq!(
        choose_run_mode(RawSceneSwitch::Off, &plan, &RawSceneSection::default()),
        Err(ScenePlanError::DualCamFlipInVideo),
        "видео этого не обещает"
    );
    let single =
        SceneRunPlan::of(&plan_with(&[BudgetAction::FlipFront]), &RawSceneSection::default()).expect("план годится");
    assert!(
        single.action_rules.front_hold < scene.action_rules.front_hold,
        "без Dual-Cam ждать незачем"
    );
}

#[test]
fn a_pinch_expects_a_cold_neighbour_only_above_the_rate_where_the_scene_forbids_a_warm_one() {
    for (fps, neighbour) in [
        (BudgetFps::Fps24, NeighbourCamera::Warm),
        (BudgetFps::Fps30, NeighbourCamera::Warm),
        (BudgetFps::Fps50, NeighbourCamera::Cold),
        (BudgetFps::Fps60, NeighbourCamera::Cold),
    ] {
        let plan = VideoBudgetPlan {
            fps,
            ..plan_with(&[BudgetAction::LensPinch])
        };
        let scene = SceneRunPlan::of(&plan, &RawSceneSection::default()).expect("план годится");
        assert_eq!(scene.action_rules.neighbour, neighbour, "{fps:?}");
    }
}

#[test]
fn the_expected_neighbour_follows_the_configured_threshold() {
    let section = RawSceneSection {
        warm_neighbour_up_to_fps: camera_contract::stream::TargetFrameRate::new(60).expect("60 к/с"),
        ..RawSceneSection::default()
    };
    let plan = plan_with(&[BudgetAction::LensPinch]);
    assert_eq!(plan.fps, BudgetFps::Fps60);

    let scene = SceneRunPlan::of(&plan, &section).expect("план годится");
    assert_eq!(
        scene.action_rules.neighbour,
        NeighbourCamera::Warm,
        "порог поднят настройкой"
    );
}
