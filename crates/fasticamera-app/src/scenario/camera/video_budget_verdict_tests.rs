//! Тесты вердикта: что проваливает прогон в `enforce`, что только предупреждает в `measure_only`, а что жёстко в обоих.

use super::super::video_budget_report::{ReportInput, build_report};
use super::super::video_budget_test_support::*;
use crate::video_budget_config::{BudgetAcceptance, VideoBudgetPlan};

fn plan(acceptance: BudgetAcceptance) -> VideoBudgetPlan {
    VideoBudgetPlan {
        acceptance,
        ..VideoBudgetPlan::default()
    }
}

fn violations(input: ReportInput) -> Vec<String> {
    build_report(input).violations
}

#[test]
fn a_clean_recording_passes_in_both_modes() {
    for acceptance in [BudgetAcceptance::MeasureOnly, BudgetAcceptance::Enforce] {
        let found = violations(input_for(plan(acceptance), clean_measurement()));
        assert!(found.is_empty(), "{acceptance:?}: {found:?}");
    }
}

#[test]
fn a_lost_frame_fails_enforce_but_only_shows_in_the_numbers_for_measure_only() {
    let mut measurement = clean_measurement();
    measurement.integrity_after.encoder_busy_frames += 3;

    let enforced = violations(input_for(plan(BudgetAcceptance::Enforce), measurement.clone()));
    let measured = violations(input_for(plan(BudgetAcceptance::MeasureOnly), measurement));

    assert_eq!(enforced, ["потеряно кадров за запись: 3"]);
    assert!(measured.is_empty(), "{measured:?}");
}

#[test]
fn a_loss_that_happened_before_record_does_not_fail_the_recording() {
    // Накопленные до записи 9 + 4 потерь в `clean_measurement` не должны проваливать приёмку этой записи.
    let found = violations(input_for(plan(BudgetAcceptance::Enforce), clean_measurement()));

    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn exceeding_the_gpu_budget_fails_only_enforce() {
    let mut measurement = clean_measurement();
    measurement.timing_at_stop.video_step_gpu.step_total = stats(3_600, 10_500);

    let enforced = violations(input_for(plan(BudgetAcceptance::Enforce), measurement.clone()));
    let measured = violations(input_for(plan(BudgetAcceptance::MeasureOnly), measurement));

    assert_eq!(enforced.len(), 1, "{enforced:?}");
    assert!(
        enforced[0].contains("12.50") && enforced[0].contains("11.67"),
        "нарушение называет оба числа: {enforced:?}"
    );
    assert!(measured.is_empty(), "{measured:?}");
}

#[test]
fn an_unmeasured_gpu_step_is_not_a_silent_pass_under_enforce() {
    let mut measurement = clean_measurement();
    measurement.timing_at_stop.video_step_gpu.step_total = Default::default();

    let enforced = violations(input_for(plan(BudgetAcceptance::Enforce), measurement));

    assert_eq!(enforced, ["GPU шага видео не замерен: бюджет не проверен"]);
}

#[test]
fn an_unconfirmed_suppression_fails_enforce_and_is_a_warning_in_the_report_otherwise() {
    let mut measurement = clean_measurement();
    measurement.suppression_confirmed = false;
    measurement.warnings.push("маска не подтвердилась".to_owned());

    let enforced = violations(input_for(plan(BudgetAcceptance::Enforce), measurement.clone()));
    let measured = build_report(input_for(plan(BudgetAcceptance::MeasureOnly), measurement));

    assert_eq!(enforced, ["подавление работ GPU не подтверждено статусом рендера"]);
    assert!(measured.violations.is_empty());
    assert_eq!(measured.warnings, ["маска не подтвердилась"]);
}

#[test]
fn a_lost_encoder_is_a_hard_failure_even_in_measure_only() {
    let mut measurement = clean_measurement();
    measurement.integrity_after.encoders_lost += 1;

    let found = violations(input_for(plan(BudgetAcceptance::MeasureOnly), measurement));

    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("кодер потерян"), "{found:?}");
}

#[test]
fn a_recording_that_never_reached_the_saved_file_fails_in_both_modes_with_the_reason() {
    for acceptance in [BudgetAcceptance::MeasureOnly, BudgetAcceptance::Enforce] {
        let mut input = input_for(plan(acceptance), clean_measurement());
        input.measurement = None;
        input.clip = None;
        input.early_error = Some("запись оборвалась до остановки".to_owned());

        let found = violations(input);

        assert_eq!(
            found,
            [
                "запись оборвалась до остановки",
                "ролик не записан: файл не сохранён",
                "измерение не завершено: нет итога записи"
            ],
            "{acceptance:?}"
        );
    }
}

#[test]
fn a_failed_step_is_named_in_the_violations() {
    let mut input = input_for(plan(BudgetAcceptance::MeasureOnly), clean_measurement());
    input.steps[0].passed = false;
    input.steps[0].detail = "стадия Press: путь не взведён".to_owned();

    let found = violations(input);

    assert_eq!(
        found,
        ["шаг video_budget_record не пройден: стадия Press: путь не взведён"]
    );
}

#[test]
fn a_journal_with_an_extra_or_foreign_video_fails_in_both_modes() {
    for acceptance in [BudgetAcceptance::MeasureOnly, BudgetAcceptance::Enforce] {
        let mut input = input_for(plan(acceptance), clean_measurement());
        input
            .recorded_uris
            .push("content://media/external/video/media/43".to_owned());

        let found = violations(input);

        assert_eq!(found.len(), 1, "{acceptance:?}: {found:?}");
        assert!(found[0].contains("журнал записи"), "{found:?}");
    }
}
