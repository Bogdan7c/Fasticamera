//! Тесты отчёта `video-budget`: числа из известных входов, потери только за запись, бюджет по сумме p95,
//! худший случай по размеру против предела передачи результата частями.

use android_shell::encoder_experiment::EncoderMaxBFrames;
use render_loop::path_timing::DurationStats;
use render_loop::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork};

use super::super::video_budget_test_support::*;
use super::*;
use crate::result_line::format_result_lines;
use crate::result_parts::MAX_PARTED_JSON_BYTES;
use crate::scenario::ScenarioReport;
use crate::scenario::observing::judged;

fn report_of(measurement: RecordingMeasurement) -> serde_json::Value {
    let report = build_report(input_for(VideoBudgetPlan::default(), measurement));
    serde_json::to_value(report).expect("json")
}

#[test]
fn a_clean_minute_reports_the_recording_the_rates_and_the_budget_in_milliseconds() {
    let json = report_of(clean_measurement());

    assert_eq!(json["kind"], "video_budget");
    assert_eq!(json["recording"]["recorded_ms"], 60_000);
    assert_eq!(json["recording"]["window_ms"], 60_000);
    // 3000 итераций и 3600 шагов за 60 с окна.
    assert_eq!(json["derived"]["loops_per_s"], 50.0);
    assert_eq!(json["derived"]["video_steps_per_s"], 60.0);
    // Частота сенсора за запись (кадры и метки записи), а не за всю сессию потока: она отдельным полем.
    assert_eq!(json["derived"]["sensor_fps"], 60.0);
    assert_eq!(json["derived"]["session_fps"], 59.99);
    assert_eq!(json["derived"]["recorded_s"], 60.0);
    assert_eq!(json["timing"]["window_number"], 4);
    assert_eq!(json["timing"]["video_step_gpu"]["step_total"]["p95_ms"], 6.5);
    assert_eq!(json["clip"]["uri"], "content://media/external/video/media/42");
    assert_eq!(
        json["recorded_uris"],
        serde_json::json!(["content://media/external/video/media/42"])
    );
    assert_eq!(json["violations"], serde_json::json!([]));
}

#[test]
fn losses_are_the_growth_during_this_recording_and_exclude_everything_counted_before_record() {
    let mut measurement = clean_measurement();
    // До записи за жизнь процесса накопилось 9 потерь камеры и 4 «занят кодер»; за запись добавилось 6 и 2.
    measurement.integrity_after.camera_lost_frames = 9 + 6;
    measurement.integrity_after.encoder_busy_frames = 4 + 2;
    measurement.integrity_after.queue_overflow_frames = 5;
    measurement.integrity_after.queue_overflow_outside_recording_frames = 11;

    let json = report_of(measurement);

    assert_eq!(json["losses"]["camera_lost_frames"], 6);
    assert_eq!(json["losses"]["encoder_busy_frames"], 2);
    assert_eq!(
        json["losses"]["frames_lost"], 13,
        "6 камеры + 2 «кодер занят» + 5 вытеснено из очереди: каждая причина считает свои кадры, без накопленных 9 + 4"
    );
    assert_eq!(json["losses"]["frames_composed"], 3_600);
    assert_eq!(
        json["losses"]["queue_overflow_frames"], 5,
        "вытеснение в записи — отдельная причина потери"
    );
    assert_eq!(
        json["losses"]["queue_overflow_outside_recording_frames"], 11,
        "вытеснение вне записи видно, но в потери файла не входит"
    );
}

#[test]
fn a_recording_without_losses_has_no_loss_fields_but_still_says_zero_frames_lost() {
    let json = report_of(clean_measurement());

    assert_eq!(json["losses"]["frames_lost"], 0);
    assert!(json["losses"].get("camera_lost_frames").is_none(), "{json}");
    assert!(json["losses"].get("faults").is_none(), "{json}");
}

#[test]
fn the_gpu_budget_is_the_sum_of_two_p95_against_the_fraction_of_the_frame_period() {
    let json = report_of(clean_measurement());

    let budget = &json["budget"];
    assert_eq!(budget["target_fps"], 60);
    assert_eq!(budget["frame_period_ms"], 16.67);
    assert_eq!(budget["budget_ms"], 11.67, "16,67 мс × 0,70");
    assert_eq!(budget["gpu_video_step_p95_ms"], 6.5);
    assert_eq!(budget["gpu_display_frame_p95_ms"], 2.0);
    assert_eq!(
        budget["gpu_per_frame_p95_upper_bound_ms"], 8.5,
        "сумма p95 шага и кадра: имя поля говорит, что это верхняя оценка"
    );
    assert_eq!(budget["over_budget"], false);

    let mut heavy = clean_measurement();
    heavy.timing_at_stop.video_step_gpu.step_total = stats(3_600, 10_500);
    let json = report_of(heavy);
    assert_eq!(json["budget"]["gpu_per_frame_p95_upper_bound_ms"], 12.5);
    assert_eq!(json["budget"]["over_budget"], true, "12,5 мс > 11,67 мс");
}

#[test]
fn a_hidden_screen_adds_nothing_to_the_budget_instead_of_blocking_it() {
    let mut measurement = clean_measurement();
    measurement.timing_at_stop.display_frame_gpu.frame_total = DurationStats::default();

    let json = report_of(measurement);

    assert_eq!(json["budget"]["gpu_per_frame_p95_upper_bound_ms"], 6.5);
    assert!(json["budget"].get("gpu_display_frame_p95_ms").is_none());
}

#[test]
fn without_gpu_samples_of_the_step_the_budget_is_not_judged() {
    let mut measurement = clean_measurement();
    measurement.timing_at_stop.video_step_gpu.step_total = DurationStats::default();

    let json = report_of(measurement);

    assert!(json["budget"].get("over_budget").is_none(), "{json}");
    assert!(
        json["budget"].get("gpu_per_frame_p95_upper_bound_ms").is_none(),
        "{json}"
    );
}

#[test]
fn the_dual_cam_ceiling_lowers_the_target_frequency_of_the_budget() {
    let mut input = input_for(VideoBudgetPlan::default(), clean_measurement());
    input.clip.as_mut().expect("clip").expect.max_fps = Some(30);

    let json = serde_json::to_value(build_report(input)).expect("json");

    assert_eq!(json["budget"]["target_fps"], 30);
    assert_eq!(json["budget"]["frame_period_ms"], 33.33);
}

#[test]
fn a_window_that_did_not_last_gives_no_rates_instead_of_infinity() {
    let mut measurement = clean_measurement();
    measurement.window_ms = 0;

    let json = report_of(measurement);

    assert!(json["derived"].get("loops_per_s").is_none(), "{json}");
    assert!(json["derived"].get("video_steps_per_s").is_none(), "{json}");
}

#[test]
fn the_observed_suppression_and_late_latch_are_reported_from_the_render_status() {
    let mut measurement = clean_measurement();
    measurement.gpu_work_suppression_at_stop =
        GpuWorkSuppression::NONE.suppressing(SuppressibleGpuWork::UiOverlayDrawing);
    measurement.late_latch = LateLatchMode::BeforeCameraPoll;

    let json = report_of(measurement);

    assert_eq!(
        json["applied"]["gpu_work_suppression"],
        serde_json::json!(["ui_overlay_drawing"])
    );
    assert_eq!(json["applied"]["late_latch"], "before_camera_poll");
    assert_eq!(json["applied"]["suppression_confirmed"], true);
}

#[test]
fn the_encoder_operating_rate_of_the_launch_is_reported_as_a_percent_of_the_file_rate() {
    let mut raised_input = input_for(VideoBudgetPlan::default(), clean_measurement());
    raised_input.encoder_operating_rate = EncoderOperatingRate::from_percent(150).expect("150% допустимо");
    let raised = serde_json::to_value(build_report(raised_input)).expect("json");
    assert_eq!(raised["applied"]["encoder_operating_rate_percent"], 150);

    // Без параметра запуска пишется сотня: прогон A/B сверяют по числу, а не по его отсутствию.
    let default = report_of(clean_measurement());
    assert_eq!(default["applied"]["encoder_operating_rate_percent"], 100);
}

#[test]
fn the_encoder_experiment_of_the_launch_is_reported_with_zero_b_frames_kept_apart_from_not_set() {
    let mut requested_input = input_for(VideoBudgetPlan::default(), clean_measurement());
    requested_input.encoder_experiment = EncoderExperiment {
        max_b_frames: EncoderMaxBFrames::from_config(Some(0)).expect("ноль допустим"),
        muxer_write: EncoderMuxerWrite::Decoupled,
    };
    let requested = serde_json::to_value(build_report(requested_input)).expect("json");
    assert_eq!(
        requested["applied"]["encoder_max_b_frames"], 0,
        "ноль — явный запрет, поле есть"
    );
    assert_eq!(requested["applied"]["encoder_muxer_write"], "decoupled");

    // Без параметров запуска: B-кадры не заказаны (поля нет), запись пишется как всегда и это названо.
    let default = report_of(clean_measurement());
    assert!(
        default["applied"].get("encoder_max_b_frames").is_none(),
        "не задано — поля нет"
    );
    assert_eq!(default["applied"]["encoder_muxer_write"], "inline");
}

#[test]
fn the_worst_case_report_with_every_field_and_long_texts_fits_the_parted_result_limit() {
    let mut input = input_for(
        VideoBudgetPlan {
            actions: vec![
                crate::video_budget_config::BudgetAction::PauseResume,
                crate::video_budget_config::BudgetAction::Still,
                crate::video_budget_config::BudgetAction::Zoom,
                crate::video_budget_config::BudgetAction::FlipFront,
            ],
            gpu_work_suppression: vec![
                SuppressibleGpuWork::ColorScopes,
                SuppressibleGpuWork::UiOverlayDrawing,
                SuppressibleGpuWork::ViewfinderDenoise,
            ],
            acceptance: crate::video_budget_config::BudgetAcceptance::Enforce,
            ..VideoBudgetPlan::default()
        },
        worst_measurement(),
    );
    input.heat_start = Some(worst_heat());
    input.heat_end = Some(worst_heat());
    input.input_refusals = 999_999;
    input.early_error = Some(long_text("шаг провален"));
    input.steps = (0..7)
        .map(|index| super::super::video_ui_smoke_report::VideoUiStepRecord {
            name: "video_budget_record",
            passed: index % 2 == 0,
            duration_ms: 599_999,
            detail: long_text("подробность шага"),
        })
        .collect();
    let report = build_report(input);
    assert!(!report.violations.is_empty(), "худший случай обязан быть провальным");

    // Через ту же дорогу, что и в приложении: `judged` кладёт нарушения и в `error`, и в отчёт (двойной вес).
    let violations = report.violations.clone();
    let outcome = judged(report, violations);
    let lines = format_result_lines(&ScenarioReport {
        scenario: "video-budget".to_owned(),
        outcome,
    });

    let json = lines.json();
    assert!(
        json.len() <= MAX_PARTED_JSON_BYTES,
        "худший отчёт {} байт, предел передачи частями {MAX_PARTED_JSON_BYTES}",
        json.len()
    );
    let parsed: serde_json::Value = serde_json::from_str(json).expect("JSON");
    assert!(
        parsed.get("report").is_some_and(serde_json::Value::is_object),
        "отчёт не заменён сообщением «не помещается»: {}",
        &json[..json.len().min(300)]
    );
}

#[test]
fn repeated_frames_are_one_group_and_are_not_duplicated_among_the_loss_counters() {
    let mut measurement = clean_measurement();
    measurement.integrity_after.hidden_frame_fillers = 12;
    measurement.integrity_after.front_doubled_frames = 300;
    measurement.integrity_after.held_transition_frames = 5;
    measurement.integrity_after.front_duplicate_collided = 4;

    let json = report_of(measurement);

    assert_eq!(
        json["losses"]["repeated_frames"],
        serde_json::json!({
            "hidden_frame_fillers": 12,
            "front_doubled_frames": 300,
            "held_transition_frames": 5,
            "front_duplicates_given_to_live_frames": 4,
            "total": 321,
        })
    );
    assert!(json["losses"].get("front_duplicate_collided").is_none());
    // Число живёт только в группе: у счётчиков потерь его нет, и повторы потерями не считаются.
    assert!(json["losses"].get("hidden_frame_fillers").is_none());
    assert!(json["losses"].get("front_doubled_frames").is_none());
    assert_eq!(json["losses"]["frames_lost"], 0);
}

#[test]
fn a_recording_without_repeats_has_no_repeated_frames_group() {
    let json = report_of(clean_measurement());
    assert!(json["losses"].get("repeated_frames").is_none());
}

#[test]
fn the_report_carries_the_stabilizer_section_with_both_snapshots_and_their_difference() {
    let json = report_of(clean_measurement());

    let section = &json["stabilizer"];
    assert_eq!(section["presence"], "active");
    // Снимки лежат в отчёте как есть, со временем по CLOCK_BOOTTIME.
    assert_eq!(section["before"]["boottime_ns"], 5_000_000_000_i64);
    assert_eq!(section["before"]["frames_at_bounds_limit"], 100);
    assert_eq!(section["after"]["boottime_ns"], 65_400_000_000_i64);
    assert_eq!(section["after"]["frames_at_bounds_limit"], 124);
    // Разность: after - before по каждому счётчику.
    assert_eq!(section["delta"]["degraded_frames"], 6);
    assert_eq!(section["delta"]["frames_at_bounds_limit"], 24);
    assert_eq!(section["delta"]["frames_at_horizon_limit"], 3);
    assert_eq!(section["delta"]["frames_without_vertical_reference"], 1);
    assert_eq!(section["delta"]["frames_with_fallback_metadata"], 8);
    assert_eq!(section["delta_until_stop"]["frames_at_bounds_limit"], 20);
    assert_eq!(section["counters_restarted"], false);
}

#[test]
fn a_recording_that_never_reached_the_file_has_no_stabilizer_section() {
    let report = build_report(ReportInput {
        measurement: None,
        ..input_for(VideoBudgetPlan::default(), clean_measurement())
    });

    assert!(
        report.stabilizer.is_none(),
        "нет итога записи — нет и раздела, а не нулевой раздел"
    );
}

#[test]
fn the_report_carries_the_pre_record_pause_of_the_plan() {
    let plan = VideoBudgetPlan {
        pre_record_ms: 2_500,
        ..VideoBudgetPlan::default()
    };
    let json = serde_json::to_value(build_report(input_for(plan, clean_measurement()))).expect("json");

    assert_eq!(json["plan"]["pre_record_ms"], 2_500);
    let default_json = report_of(clean_measurement());
    assert_eq!(
        default_json["plan"]["pre_record_ms"], 0,
        "поле пишется всегда: по нему отличают прогон без паузы"
    );
}
