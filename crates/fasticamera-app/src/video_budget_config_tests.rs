//! Тесты плана `video_budget`: умолчания, каждое неверное значение — ошибка с именем поля, неизвестное поле — отказ.

use super::*;

fn parse(json: &str) -> Result<VideoBudgetPlan, serde_json::Error> {
    serde_json::from_str(json)
}

#[test]
fn an_empty_plan_is_4k60_sdr_standard_for_a_minute_measure_only() {
    let plan = parse("{}").expect("пустой план = умолчания");
    assert_eq!(plan.resolution, BudgetResolution::Uhd4K);
    assert_eq!(plan.fps, BudgetFps::Fps60);
    assert_eq!(plan.color, BudgetColor::Sdr);
    assert_eq!(plan.stabilization, BudgetStabilization::Standard);
    assert_eq!(plan.duration_ms, 60_000);
    assert_eq!(plan.pre_record_ms, 0, "без поля — нажимать Record сразу, как раньше");
    assert_eq!(plan.pre_record(), Duration::ZERO);
    assert!(plan.actions.is_empty());
    assert!(!plan.dual_cam);
    assert_eq!(plan.camera_screen, BudgetCameraScreen::KeepRunning);
    assert!(plan.gpu_work_suppression.is_empty());
    assert_eq!(plan.gpu_budget_fraction, 0.70, "решение владельца 10.12.2026");
    assert_eq!(plan.acceptance, BudgetAcceptance::MeasureOnly);
    assert_eq!(plan, VideoBudgetPlan::default());
    assert_eq!(plan.validate(), Ok(()));
}

#[test]
fn every_field_is_read_by_the_documented_name_and_value() {
    let plan = parse(
        r#"{"resolution":"1080p","fps":30,"color":"log","stabilization":"horizon","duration_ms":8000,
            "actions":["pause_resume","still","zoom"],"dual_cam":true,"camera_screen":"keep_running",
            "gpu_work_suppression":["ui_overlay_drawing","color_scopes"],"gpu_budget_fraction":0.8,
            "acceptance":"enforce"}"#,
    )
    .expect("полный план");
    assert_eq!(plan.resolution.to_contract(), VideoResolution::P1080);
    assert_eq!(plan.fps.to_contract(), VideoFps::Fps30);
    assert_eq!(plan.color.to_contract(), VideoColorProfile::LogAcescct);
    assert_eq!(plan.stabilization.to_contract(), StabilizationMode::Horizon);
    assert_eq!(plan.duration(), Duration::from_millis(8_000));
    assert_eq!(
        plan.actions,
        [BudgetAction::PauseResume, BudgetAction::Still, BudgetAction::Zoom]
    );
    assert!(plan.dual_cam);
    assert_eq!(plan.acceptance, BudgetAcceptance::Enforce);
    let mask = plan.suppression_mask();
    assert!(mask.suppresses(SuppressibleGpuWork::UiOverlayDrawing));
    assert!(mask.suppresses(SuppressibleGpuWork::ColorScopes));
    assert!(!mask.suppresses(SuppressibleGpuWork::ScreenPresentation));
    assert_eq!(plan.validate(), Ok(()));
}

#[test]
fn the_three_resolutions_and_four_rates_map_to_the_format_popover_values() {
    for (name, expected) in [
        ("720p", VideoResolution::P720),
        ("1080p", VideoResolution::P1080),
        ("4k", VideoResolution::Uhd4K),
    ] {
        let plan = parse(&format!(r#"{{"resolution":"{name}"}}"#)).expect(name);
        assert_eq!(plan.resolution.to_contract(), expected, "{name}");
    }
    for rate in [24_u32, 30, 50, 60] {
        let plan = parse(&format!(r#"{{"fps":{rate}}}"#)).expect("частота");
        assert_eq!(plan.fps.to_contract().as_u32(), rate);
        assert_eq!(u32::from(plan.fps), rate, "обратно в число без потерь");
    }
}

#[test]
fn unknown_values_and_unknown_fields_are_rejected_loudly() {
    for bad in [
        r#"{"resolution":"8k"}"#,
        r#"{"resolution":"4K"}"#,
        r#"{"fps":120}"#,
        r#"{"fps":59}"#,
        r#"{"fps":"60"}"#,
        r#"{"color":"hdr"}"#,
        r#"{"stabilization":"max"}"#,
        r#"{"actions":["dance"]}"#,
        r#"{"camera_screen":"hidden"}"#,
        r#"{"gpu_work_suppression":["everything"]}"#,
        r#"{"acceptance":"strict"}"#,
        r#"{"durationms":1000}"#,
        r#"{"duration_ms":"60"}"#,
    ] {
        assert!(parse(bad).is_err(), "{bad} обязан быть отвергнут");
    }
    let error = parse(r#"{"fps":59}"#).expect_err("59 к/с").to_string();
    assert!(error.contains("24, 30, 50 и 60"), "{error}");
}

fn plan_with(edit: impl FnOnce(&mut VideoBudgetPlan)) -> Result<(), VideoBudgetPlanError> {
    let mut plan = VideoBudgetPlan::default();
    edit(&mut plan);
    plan.validate()
}

#[test]
fn duration_must_stay_in_range_and_be_long_enough_for_actions() {
    assert_eq!(
        plan_with(|plan| plan.duration_ms = MIN_DURATION_MS - 1),
        Err(VideoBudgetPlanError::DurationOutOfRange {
            value: MIN_DURATION_MS - 1
        })
    );
    assert_eq!(
        plan_with(|plan| plan.duration_ms = MAX_DURATION_MS + 1),
        Err(VideoBudgetPlanError::DurationOutOfRange {
            value: MAX_DURATION_MS + 1
        })
    );
    assert_eq!(plan_with(|plan| plan.duration_ms = MIN_DURATION_MS), Ok(()));
    assert_eq!(plan_with(|plan| plan.duration_ms = MAX_DURATION_MS), Ok(()));
    assert_eq!(
        plan_with(|plan| {
            plan.duration_ms = MIN_DURATION_WITH_ACTIONS_MS - 1;
            plan.actions = vec![BudgetAction::Still];
        }),
        Err(VideoBudgetPlanError::DurationTooShortForActions {
            value: MIN_DURATION_WITH_ACTIONS_MS - 1,
            actions: 1
        })
    );
    assert_eq!(
        plan_with(|plan| {
            plan.duration_ms = MIN_DURATION_WITH_ACTIONS_MS;
            plan.actions = vec![BudgetAction::Still];
        }),
        Ok(())
    );
}

#[test]
fn errors_name_the_offending_field() {
    let duration = plan_with(|plan| plan.duration_ms = 5).expect_err("длина").to_string();
    assert!(duration.contains("video_budget.duration_ms"), "{duration}");
    let fraction = plan_with(|plan| plan.gpu_budget_fraction = 0.0)
        .expect_err("доля")
        .to_string();
    assert!(fraction.contains("video_budget.gpu_budget_fraction"), "{fraction}");
    let duplicate = plan_with(|plan| {
        plan.actions = vec![BudgetAction::Zoom, BudgetAction::Zoom];
    })
    .expect_err("повтор")
    .to_string();
    assert!(duplicate.contains("video_budget.actions"), "{duplicate}");
}

#[test]
fn budget_fraction_must_be_a_finite_number_in_zero_exclusive_one_inclusive() {
    for bad in [0.0, -0.1, 1.0001, f64::NAN, f64::INFINITY] {
        assert!(
            matches!(
                plan_with(|plan| plan.gpu_budget_fraction = bad),
                Err(VideoBudgetPlanError::GpuBudgetFractionOutOfRange { .. })
            ),
            "{bad}"
        );
    }
    assert_eq!(plan_with(|plan| plan.gpu_budget_fraction = 1.0), Ok(()));
    assert_eq!(plan_with(|plan| plan.gpu_budget_fraction = 0.01), Ok(()));
}

#[test]
fn a_suspended_camera_screen_is_refused_with_the_way_to_get_that_rung() {
    let error = plan_with(|plan| plan.camera_screen = BudgetCameraScreen::Suspended).expect_err("без экрана");
    assert_eq!(error, VideoBudgetPlanError::CameraScreenSuspended);
    let text = error.to_string();
    assert!(text.contains("video_budget.camera_screen"), "{text}");
    assert!(
        text.contains("ui_overlay_drawing") && text.contains("video-probe"),
        "{text}"
    );
}

#[test]
fn screen_presentation_is_split_out_of_the_mask_that_is_safe_to_apply_before_recording() {
    let mut plan = VideoBudgetPlan {
        gpu_work_suppression: vec![
            SuppressibleGpuWork::UiOverlayDrawing,
            SuppressibleGpuWork::ScreenPresentation,
        ],
        ..VideoBudgetPlan::default()
    };
    assert!(plan.suppresses_screen_presentation());
    let early = plan.suppression_mask_with_screen_alive();
    assert!(early.suppresses(SuppressibleGpuWork::UiOverlayDrawing));
    assert!(
        !early.suppresses(SuppressibleGpuWork::ScreenPresentation),
        "до записи экран обязан принимать нажатия"
    );
    assert!(
        plan.suppression_mask()
            .suppresses(SuppressibleGpuWork::ScreenPresentation)
    );
    assert_eq!(plan.validate(), Ok(()), "без действий показ экрана подавить можно");

    plan.actions = vec![BudgetAction::PauseResume];
    plan.duration_ms = 10_000;
    assert_eq!(
        plan.validate(),
        Err(VideoBudgetPlanError::ScreenPresentationWithActions)
    );
}

#[test]
fn flip_front_cannot_be_combined_with_dual_cam() {
    assert_eq!(
        plan_with(|plan| {
            plan.dual_cam = true;
            plan.duration_ms = 10_000;
            plan.actions = vec![BudgetAction::FlipFront];
        }),
        Err(VideoBudgetPlanError::FlipFrontWithDualCam)
    );
    assert_eq!(
        plan_with(|plan| {
            plan.dual_cam = true;
            plan.duration_ms = 10_000;
            plan.actions = vec![BudgetAction::Still];
        }),
        Ok(())
    );
}

#[test]
fn horizon_in_4k_above_30_fps_is_refused_naming_the_way_out_and_never_swapped_silently() {
    for fps in [BudgetFps::Fps50, BudgetFps::Fps60] {
        let result = plan_with(|plan| {
            plan.resolution = BudgetResolution::Uhd4K;
            plan.fps = fps;
            plan.stabilization = BudgetStabilization::Horizon;
        });
        assert_eq!(
            result,
            Err(VideoBudgetPlanError::StabilizationUnavailableForFormat {
                resolution: VideoResolution::Uhd4K,
                fps: fps.to_contract(),
                reason: StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K,
            }),
            "4K {fps:?} + horizon"
        );
    }
    let message = plan_with(|plan| plan.stabilization = BudgetStabilization::Horizon)
        .expect_err("4K60 по умолчанию + horizon")
        .to_string();
    assert!(
        message.contains("video_budget.stabilization") && message.contains("1080p") && message.contains("30"),
        "ошибка называет поле и выход: {message}"
    );
}

#[test]
fn horizon_stays_valid_where_the_rule_allows_it_and_other_modes_stay_valid_in_4k60() {
    for (resolution, fps) in [
        (BudgetResolution::Uhd4K, BudgetFps::Fps24),
        (BudgetResolution::Uhd4K, BudgetFps::Fps30),
        (BudgetResolution::P1080, BudgetFps::Fps60),
        (BudgetResolution::P720, BudgetFps::Fps60),
    ] {
        assert_eq!(
            plan_with(|plan| {
                plan.resolution = resolution;
                plan.fps = fps;
                plan.stabilization = BudgetStabilization::Horizon;
            }),
            Ok(()),
            "{resolution:?} {fps:?} + horizon"
        );
    }
    for stabilization in [
        BudgetStabilization::Off,
        BudgetStabilization::Standard,
        BudgetStabilization::Action,
    ] {
        assert_eq!(plan_with(|plan| plan.stabilization = stabilization), Ok(()));
    }
}

#[test]
fn pre_record_ms_is_read_by_name_and_accepts_the_whole_range() {
    let plan = parse(r#"{"pre_record_ms":2500}"#).expect("план с паузой");
    assert_eq!(plan.pre_record(), Duration::from_millis(2_500));
    assert_eq!(plan.validate(), Ok(()));
    for edge in [0, MAX_PRE_RECORD_MS] {
        assert_eq!(
            plan_with(|plan| plan.pre_record_ms = edge),
            Ok(()),
            "граница {edge} допустима"
        );
    }
}

#[test]
fn pre_record_ms_outside_the_range_is_refused_with_the_field_name() {
    for bad in [-1, MAX_PRE_RECORD_MS + 1, i64::MAX] {
        let error = plan_with(|plan| plan.pre_record_ms = bad).expect_err("вне диапазона");
        assert_eq!(error, VideoBudgetPlanError::PreRecordOutOfRange { value: bad });
        assert!(error.to_string().contains("video_budget.pre_record_ms"), "{error}");
    }
    // Из JSON отрицательное число доходит до проверки плана (а не падает в serde без имени поля).
    let from_json = parse(r#"{"pre_record_ms":-5}"#).expect("читается");
    assert!(
        from_json
            .validate()
            .expect_err("отказ")
            .to_string()
            .contains("video_budget.pre_record_ms")
    );
}
