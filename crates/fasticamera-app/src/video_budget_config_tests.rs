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

/// Сам план не знает, что снимется (видео или сцена): переворот в Dual-Cam разрешает или отвергает `choose_run_mode`.
#[test]
fn dual_cam_goes_together_with_actions() {
    for action in [BudgetAction::Still, BudgetAction::FlipFront] {
        assert_eq!(
            plan_with(|plan| {
                plan.dual_cam = true;
                plan.duration_ms = 10_000;
                plan.actions = vec![action];
            }),
            Ok(()),
            "{action:?}"
        );
    }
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

fn control_plan(duration_ms: u64, actions: &[&str]) -> Result<VideoBudgetPlan, VideoBudgetPlanError> {
    let list = actions
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(",");
    let plan: VideoBudgetPlan =
        parse(&format!(r#"{{"duration_ms":{duration_ms},"actions":[{list}]}}"#)).expect("форма плана верна");
    plan.validate().map(|()| plan)
}

#[test]
fn the_camera_control_actions_are_read_by_their_documented_names() {
    let names = [
        ("metering_tap", BudgetAction::MeteringTap),
        ("lock_hold", BudgetAction::LockHold),
        ("lock_release", BudgetAction::LockRelease),
        ("ev_shift", BudgetAction::EvShift),
        ("ev_reset", BudgetAction::EvReset),
        ("manual_exposure", BudgetAction::ManualExposure),
        ("auto_exposure", BudgetAction::AutoExposure),
        ("white_phone", BudgetAction::WhitePhone),
        ("white_auto", BudgetAction::WhiteAuto),
        ("white_manual", BudgetAction::WhiteManual),
    ];
    for (name, expected) in names {
        let parsed: BudgetAction = serde_json::from_str(&format!("\"{name}\"")).expect("имя действия");
        assert_eq!(parsed, expected, "{name}");
        assert!(
            parsed.is_camera_control(),
            "{name}: управление кадром подтверждается движком"
        );
    }
    for old in [
        BudgetAction::PauseResume,
        BudgetAction::Still,
        BudgetAction::Zoom,
        BudgetAction::FlipFront,
    ] {
        assert!(
            !old.is_camera_control(),
            "{old:?}: прежнее действие подтверждается экраном и рендером"
        );
    }
}

#[test]
fn a_full_forty_second_recording_with_every_control_action_is_a_valid_plan() {
    let all = [
        "metering_tap",
        "lock_hold",
        "lock_release",
        "ev_shift",
        "ev_reset",
        "manual_exposure",
        "auto_exposure",
        "white_phone",
        "white_auto",
        "white_manual",
    ];

    let plan = control_plan(40_000, &all).expect("40 с хватает: 10 действий и 11 долей по 3 с и более");

    assert_eq!(plan.actions.len(), 10);
}

#[test]
fn a_recording_too_short_for_its_control_actions_is_refused_with_the_needed_length() {
    let all = ["metering_tap", "ev_shift", "lock_hold", "white_phone"];

    // 4 действия и 5 долей по 3000 мс = 15 000 мс; 14 000 не хватает.
    assert_eq!(
        control_plan(14_000, &all),
        Err(VideoBudgetPlanError::DurationTooShortForControlActions {
            value: 14_000,
            actions: 4,
            required: 15_000
        })
    );
    assert!(control_plan(15_000, &all).is_ok());
    // Прежние действия под это правило не попадают: им хватает 6 секунд, как раньше.
    assert!(control_plan(6_000, &["pause_resume", "still", "zoom", "flip_front"]).is_ok());
}

#[test]
fn a_releasing_action_before_or_without_its_pair_is_refused() {
    for (releasing, pair, name) in [
        (BudgetAction::LockRelease, BudgetAction::LockHold, "lock_release"),
        (BudgetAction::EvReset, BudgetAction::EvShift, "ev_reset"),
        (
            BudgetAction::AutoExposure,
            BudgetAction::ManualExposure,
            "auto_exposure",
        ),
    ] {
        let expected = Err(VideoBudgetPlanError::ActionWithoutEarlierPair {
            action: releasing,
            requires: pair,
        });
        assert_eq!(control_plan(60_000, &[name]), expected, "{name} без пары");
        let pair_name = match pair {
            BudgetAction::LockHold => "lock_hold",
            BudgetAction::EvShift => "ev_shift",
            _ => "manual_exposure",
        };
        assert_eq!(control_plan(60_000, &[name, pair_name]), expected, "{name} раньше пары");
        assert!(control_plan(60_000, &[pair_name, name]).is_ok(), "{name} после пары");
    }
}

#[test]
fn an_ev_shift_inside_the_fully_manual_window_is_refused_because_the_engine_ignores_it() {
    assert_eq!(
        control_plan(60_000, &["manual_exposure", "ev_shift", "ev_reset", "auto_exposure"]),
        Err(VideoBudgetPlanError::EvShiftWhileFullyManual)
    );
    assert!(
        control_plan(60_000, &["ev_shift", "manual_exposure", "auto_exposure", "ev_reset"]).is_ok(),
        "сдвиг до ручной экспозиции и сброс после возврата в авто — допустимы"
    );
}

#[test]
fn actions_that_break_or_freeze_under_a_lock_are_refused_between_lock_hold_and_lock_release() {
    for broken in ["metering_tap", "ev_shift", "white_auto"] {
        let expected_action = match broken {
            "metering_tap" => BudgetAction::MeteringTap,
            "ev_shift" => BudgetAction::EvShift,
            _ => BudgetAction::WhiteAuto,
        };
        assert_eq!(
            control_plan(60_000, &["lock_hold", broken, "lock_release"]),
            Err(VideoBudgetPlanError::ActionWhileLocked {
                action: expected_action
            }),
            "{broken} под блокировкой"
        );
        assert!(
            control_plan(60_000, &[broken, "lock_hold", "lock_release"]).is_ok(),
            "{broken} до блокировки"
        );
        assert!(
            control_plan(60_000, &["lock_hold", "lock_release", broken]).is_ok(),
            "{broken} после снятия блокировки"
        );
    }
}

fn before_recording_plan(
    before: &[BudgetAction],
    during: &[BudgetAction],
    settle_ms: u64,
) -> Result<VideoBudgetPlan, VideoBudgetPlanError> {
    let plan = VideoBudgetPlan {
        actions_before_recording: before.to_vec(),
        actions: during.to_vec(),
        before_recording_settle_ms: settle_ms,
        duration_ms: 40_000,
        ..VideoBudgetPlan::default()
    };
    plan.validate().map(|()| plan)
}

#[test]
fn actions_before_recording_are_read_by_name_and_default_to_a_settle_longer_than_the_journal_prehistory() {
    let plan: VideoBudgetPlan =
        parse(r#"{"actions_before_recording":["zoom","ev_shift"],"before_recording_settle_ms":4500}"#)
            .expect("форма плана верна");
    let default_plan = parse("{}").expect("пустой план");

    assert_eq!(
        plan.actions_before_recording,
        vec![BudgetAction::Zoom, BudgetAction::EvShift]
    );
    assert_eq!(plan.before_recording_settle(), Duration::from_millis(4_500));
    assert_eq!(plan.validate(), Ok(()));
    assert!(default_plan.actions_before_recording.is_empty());
    assert_eq!(
        default_plan.before_recording_settle_ms, 3_000,
        "умолчание — 3 с, дольше предыстории журнала в 2 с"
    );
}

#[test]
fn pause_and_still_cannot_be_done_before_the_recording_exists() {
    for action in [BudgetAction::PauseResume, BudgetAction::Still] {
        let error = before_recording_plan(&[action], &[], 3_000).expect_err("без записи нельзя");

        assert_eq!(error, VideoBudgetPlanError::ActionNeedsRecording { action });
        assert!(
            error.to_string().contains("video_budget.actions_before_recording"),
            "{error}"
        );
    }
}

#[test]
fn an_action_cannot_be_both_before_and_during_the_recording_or_repeated() {
    let overlap = before_recording_plan(&[BudgetAction::Zoom], &[BudgetAction::Zoom], 3_000).expect_err("пересечение");
    let repeated = before_recording_plan(&[BudgetAction::Zoom, BudgetAction::Zoom], &[], 3_000).expect_err("повтор");

    assert_eq!(
        overlap,
        VideoBudgetPlanError::DuplicateActionBeforeRecording {
            action: BudgetAction::Zoom
        }
    );
    assert_eq!(
        repeated,
        VideoBudgetPlanError::DuplicateActionBeforeRecording {
            action: BudgetAction::Zoom
        }
    );
}

#[test]
fn the_order_rules_of_paired_actions_hold_before_the_recording_too() {
    let release_without_hold =
        before_recording_plan(&[BudgetAction::LockRelease], &[], 3_000).expect_err("снятие без постановки");
    let ordered = before_recording_plan(&[BudgetAction::LockHold, BudgetAction::LockRelease], &[], 3_000);

    assert!(
        matches!(
            release_without_hold,
            VideoBudgetPlanError::ActionWithoutEarlierPair { .. }
        ),
        "{release_without_hold:?}"
    );
    assert!(ordered.is_ok(), "{ordered:?}");
}

#[test]
fn the_settle_pause_must_outlast_the_journal_prehistory_and_stay_within_a_minute() {
    for bad in [0, 2_999, 60_001] {
        let error = before_recording_plan(&[BudgetAction::Zoom], &[], bad).expect_err("пауза вне диапазона");

        assert_eq!(
            error,
            VideoBudgetPlanError::BeforeRecordingSettleOutOfRange { value: bad }
        );
        assert!(
            error.to_string().contains("video_budget.before_recording_settle_ms"),
            "{error}"
        );
    }
    assert!(before_recording_plan(&[BudgetAction::Zoom], &[], 3_000).is_ok());
    // Без действий до записи пауза ничего не значит и не проверяется.
    assert!(before_recording_plan(&[], &[], 0).is_ok());
}
