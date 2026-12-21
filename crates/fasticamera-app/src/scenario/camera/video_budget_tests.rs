//! Тесты сборки сценария `video-budget`: очередь шагов по плану, отказ при «слепом» экране из конфига рендера и
//! путь плана от JSON запуска до сценария.

use render_loop::config::LateLatchMode;
use render_loop::path_timing::VideoPathTiming;
use render_loop::viewfinder::GpuWorkSuppression;

use super::super::CameraScenario;
use super::super::video_budget_denoiser::DenoiserReading;
use super::super::video_budget_stabilizer::StabilizerReading;
use super::super::video_render_integrity::RenderRecordingIntegrity;
use super::*;
use crate::runtime_config::RuntimeConfig;
use crate::video_budget_config::{BudgetAction, BudgetResolution};

fn names(plan: &VideoBudgetPlan) -> Vec<&'static str> {
    build_steps(plan, &MeasurementSlot::default())
        .iter()
        .map(|step| step.name())
        .collect()
}

#[test]
fn a_plain_plan_enters_video_picks_format_and_stabilization_then_records() {
    assert_eq!(
        names(&VideoBudgetPlan::default()),
        [
            "enter_video_mode",
            "plan_format",
            "plan_stabilization",
            "video_budget_record"
        ]
    );
}

#[test]
fn a_dual_cam_plan_brackets_the_recording_with_dual_cam_on_and_off() {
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
            "video_budget_record",
            "plan_dual_cam_off"
        ]
    );
}

fn measure_with_initial_mask(mask: GpuWorkSuppression) -> MeasureObs {
    let mut timing = VideoPathTiming::default();
    timing.switches.initial_gpu_work_suppression = mask;
    MeasureObs {
        timing,
        integrity: RenderRecordingIntegrity::default(),
        stabilizer: StabilizerReading::default(),
        denoiser: DenoiserReading::default(),
        three_a: Default::default(),
        control: Default::default(),
        gpu_work_suppression: mask,
        late_latch: LateLatchMode::Disabled,
    }
}

#[test]
fn a_screen_blinded_by_the_render_config_is_refused_up_front_with_the_way_out() {
    let blinded =
        measure_with_initial_mask(GpuWorkSuppression::NONE.suppressing(SuppressibleGpuWork::ScreenPresentation));

    let reason = refuse_screen_suppressed_at_launch(Some(&blinded)).unwrap_err();

    assert!(reason.contains("initial_gpu_work_suppression"), "{reason}");
    assert!(reason.contains("video_budget_plan.gpu_work_suppression"), "{reason}");
}

#[test]
fn other_initial_masks_and_an_unavailable_render_do_not_block_the_launch() {
    let ui_only =
        measure_with_initial_mask(GpuWorkSuppression::NONE.suppressing(SuppressibleGpuWork::UiOverlayDrawing));

    assert_eq!(refuse_screen_suppressed_at_launch(Some(&ui_only)), Ok(()));
    assert_eq!(
        refuse_screen_suppressed_at_launch(Some(&measure_with_initial_mask(GpuWorkSuppression::NONE))),
        Ok(())
    );
    assert_eq!(refuse_screen_suppressed_at_launch(None), Ok(()));
}

fn runtime_json(video_budget: &str) -> String {
    format!(
        r#"{{"build_type":"debug","log_filter":"info","camera":{{"scenarios":{{"video_budget":{video_budget}}}}}}}"#
    )
}

#[test]
fn the_launch_json_reaches_the_scenario_plan_field_by_field() {
    let config = RuntimeConfig::from_json(&runtime_json(
        r#"{"resolution":"1080p","fps":30,"color":"hlg","stabilization":"off","duration_ms":15000,
            "actions":["pause_resume","still"],"gpu_work_suppression":["ui_overlay_drawing"],
            "gpu_budget_fraction":0.6,"acceptance":"enforce"}"#,
    ))
    .expect("разбор");

    let plan = &config.camera().scenarios.video_budget;

    assert_eq!(plan.resolution, BudgetResolution::P1080);
    assert_eq!(plan.duration_ms, 15_000);
    assert_eq!(plan.actions.len(), 2);
    assert_eq!(plan.gpu_work_suppression, [SuppressibleGpuWork::UiOverlayDrawing]);
    assert_eq!(plan.gpu_budget_fraction, 0.6);
    // План превращается в очередь, которая выбирает именно этот формат (имя шага не зависит от формата, а цель — да).
    assert_eq!(names(plan).len(), 4);
}

#[test]
fn a_bad_plan_rejects_the_whole_launch_config_and_names_the_field() {
    for (plan, field) in [
        (r#"{"camera_screen":"suspended"}"#, "video_budget.camera_screen"),
        (r#"{"duration_ms":10}"#, "video_budget.duration_ms"),
        (r#"{"gpu_budget_fraction":1.5}"#, "video_budget.gpu_budget_fraction"),
        (r#"{"fps":45}"#, "fps"),
        (r#"{"resolutoin":"4k"}"#, "resolutoin"),
    ] {
        let error = RuntimeConfig::from_json(&runtime_json(plan))
            .expect_err(plan)
            .to_string();

        assert!(
            error.contains(field),
            "{plan}: ошибка не называет поле {field}: {error}"
        );
    }
}

#[test]
fn the_scenario_is_registered_under_its_name_and_builds_an_observing_scenario() {
    assert!(CameraScenario::available().contains(&CameraScenario::VideoBudget));
    assert_eq!(CameraScenario::VideoBudget.name(), "video-budget");
    assert_eq!(CameraScenario::VideoBudget.observing().name(), "video-budget");
    assert_eq!(
        CameraScenario::VideoBudget.observing().camera_screen_policy(),
        CameraScreenPolicy::KeepRunning
    );
}

#[test]
fn actions_before_recording_run_after_the_setup_and_before_the_recording_step() {
    let plan = VideoBudgetPlan {
        actions_before_recording: vec![BudgetAction::Zoom],
        ..VideoBudgetPlan::default()
    };

    assert_eq!(
        names(&plan),
        [
            "enter_video_mode",
            "plan_format",
            "plan_stabilization",
            "before_recording_actions",
            "video_budget_record"
        ]
    );
}
