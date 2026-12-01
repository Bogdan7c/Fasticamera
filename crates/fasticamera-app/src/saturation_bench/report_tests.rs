use super::*;

fn measured(fps: f64) -> Measurement {
    Measurement {
        end_reason: EndReasonName::Completed,
        warmup_frames: 10,
        measured_frames: 100,
        drained_frames: 2,
        window_ms: 1_000.0,
        frames_per_second: Some(fps),
        frame_cost_ms: Some(1_000.0 / fps),
        passes: Vec::new(),
        unmeasured_pass_frames: 0,
        mismatched_pass_frames: 0,
        timeline_fps: vec![fps],
        cost: None,
    }
}

fn row(name: &'static str, outcome: RowOutcome) -> WorkloadRow {
    WorkloadRow {
        name,
        index: 1,
        total: 1,
        outcome,
        scene: None,
        ui: None,
        digest: None,
        extras: crate::saturation_bench::extras::WorkloadExtras::default(),
        thermal_start: None,
        thermal_end: None,
        started_at_ms: None,
    }
}

fn quiet_render() -> RenderSilence {
    RenderSilence::Observed {
        before: RenderActivity::default(),
        after: RenderActivity::default(),
        delta: RenderActivity::default(),
    }
}

#[test]
fn measured_row_has_a_number_and_no_violation() {
    let ok = row(
        "viewfinder",
        RowOutcome::Measured {
            measurement: measured(250.0),
        },
    );
    assert!(ok.is_measured());
    assert_eq!(ok.violation(), None);
    assert_eq!(ok.verdict_word(), "ok");
}

#[test]
fn every_row_without_a_number_is_a_violation_with_its_own_reason() {
    let no_frames = row(
        "still",
        RowOutcome::NoFramesCompleted {
            measurement: Measurement {
                frames_per_second: None,
                frame_cost_ms: None,
                measured_frames: 0,
                ..measured(1.0)
            },
        },
    );
    assert_eq!(no_frames.verdict_word(), "no_frames");
    assert!(
        no_frames
            .violation()
            .expect("нарушение")
            .contains("не завершился ни один кадр")
    );

    let failed = row(
        "headroom_v4",
        RowOutcome::Failed {
            failure: WorkloadFailure::new(FailureKind::BuildFailed, "не хватило памяти"),
        },
    );
    assert_eq!(failed.verdict_word(), "build_failed");
    let text = failed.violation().expect("нарушение");
    assert!(
        text.starts_with("headroom_v4:") && text.contains("не хватило памяти"),
        "{text}"
    );

    let skipped = row(
        "compositor",
        RowOutcome::NotRun {
            reason: NotRunReason::Cancelled,
        },
    );
    assert_eq!(skipped.verdict_word(), "not_run");
    assert!(skipped.violation().expect("нарушение").contains("не запускалась"));

    let cancelled = row(
        "viewfinder",
        RowOutcome::Measured {
            measurement: Measurement {
                end_reason: EndReasonName::Cancelled,
                ..measured(10.0)
            },
        },
    );
    assert_eq!(cancelled.verdict_word(), "cancelled");
    assert!(
        cancelled.violation().is_some(),
        "прерванная работа с неполным окном — не зачёт"
    );
}

#[test]
fn render_activity_delta_counts_only_product_gpu_work_not_presents() {
    let before = RenderActivity {
        frames_presented: 100,
        isp_frames: 10,
        recomposed_frames: 2,
        ui_frames_drawn: 5,
    };
    let after = RenderActivity {
        frames_presented: 700,
        isp_frames: 10,
        recomposed_frames: 3,
        ui_frames_drawn: 9,
    };
    let delta = after.since(&before);
    assert_eq!(delta.frames_presented, 600, "показы — факт, не нарушение");
    assert_eq!(delta.product_gpu_frames(), 5);
    // Счётчик не может «уйти назад»: вычитание насыщающее.
    assert_eq!(before.since(&after).product_gpu_frames(), 0);
}

#[test]
fn verdict_fails_on_missing_numbers_and_on_noisy_render_but_not_within_tolerance() {
    let summary = RunSummary {
        rows: vec![row(
            "viewfinder",
            RowOutcome::Measured {
                measurement: measured(300.0),
            },
        )],
        cancelled: false,
    };
    assert_eq!(violations(&summary, &quiet_render(), 0), Vec::<String>::new());

    let noisy = RenderSilence::Observed {
        before: RenderActivity::default(),
        after: RenderActivity {
            isp_frames: 4,
            ..RenderActivity::default()
        },
        delta: RenderActivity {
            isp_frames: 4,
            ..RenderActivity::default()
        },
    };
    assert_eq!(
        violations(&summary, &noisy, 4),
        Vec::<String>::new(),
        "ровно допуск — можно"
    );
    let found = violations(&summary, &noisy, 3);
    assert_eq!(found.len(), 1);
    assert!(
        found[0].contains("4 кадров продуктовой работы GPU") && found[0].contains("допуск 3"),
        "{found:?}"
    );

    let without_render = RenderSilence::RenderUnavailable {
        reason: "нет vsync".to_owned(),
    };
    assert_eq!(violations(&summary, &without_render, 0), Vec::<String>::new());

    let broken = RunSummary {
        rows: vec![row(
            "still",
            RowOutcome::NotRun {
                reason: NotRunReason::Cancelled,
            },
        )],
        cancelled: true,
    };
    assert_eq!(violations(&broken, &quiet_render(), 0).len(), 1);
}

#[test]
fn row_serializes_with_a_state_tag_for_the_detail_line() {
    let json = serde_json::to_value(row(
        "scopes_parade",
        RowOutcome::Failed {
            failure: WorkloadFailure::new(FailureKind::SlotsMismatch, "3 против 2"),
        },
    ))
    .expect("json");
    assert_eq!(json["outcome"]["state"], "failed");
    assert_eq!(json["outcome"]["failure"]["kind"], "slots_mismatch");
    assert_eq!(json["name"], "scopes_parade");
}

#[test]
fn cost_summary_reports_three_significant_digits_p95_and_max_of_step_costs() {
    // 10 шагов: девять по 200 к/с (5 мс на кадр) и один «просевший» по 100 к/с (10 мс на кадр).
    let mut fps = vec![200.0; 9];
    fps.push(100.0);
    let cost = cost_summary(Some(5.5555), &fps).expect("шаги с кадрами есть");
    assert_eq!(cost.frame_cost_ms, 5.56, "три значащие цифры");
    assert_eq!(cost.steps_with_frames, 10);
    assert_eq!(cost.step_cost_max_ms, 10.0);
    assert_eq!(
        cost.step_cost_p95_ms, 10.0,
        "p95 из 10 шагов — самый дорогой (ближайший ранг)"
    );
    // Шаг без кадров не входит в цену кадра и не превращается в «бесконечность».
    let with_empty_step = cost_summary(Some(5.0), &[200.0, 0.0]).expect("один шаг с кадрами");
    assert_eq!(
        (with_empty_step.steps_with_frames, with_empty_step.step_cost_max_ms),
        (1, 5.0)
    );
    assert_eq!(cost_summary(Some(5.0), &[0.0, 0.0]), None, "ни одного шага с кадрами");
    assert_eq!(cost_summary(None, &[100.0]), None, "цены нет — сводки нет");
}

/// Строка работы паритета с цифрой цены и заданным исходом паритета.
fn parity_row(parity: crate::saturation_bench::parity_report::ParityOutcome) -> WorkloadRow {
    let mut parity_row = row(
        "look_parity_agx_bands",
        RowOutcome::Measured {
            measurement: measured(100.0),
        },
    );
    parity_row.extras.parity = Some(parity);
    parity_row
}

fn parity_record(excess: f32) -> crate::saturation_bench::parity_report::ParityRecord {
    crate::saturation_bench::parity_report::ParityRecord {
        allowance: "standard",
        tolerance: 1.0e-5,
        worst_math_excess: excess,
        worst_max_abs: 4.0e-4,
        worst_scene: "hue_sweep",
        scenes_measured: 7,
        fp16_math_excess: excess,
        preferred_math_excess: excess,
        preferred_format: "rgb10a2",
        violations: Vec::new(),
    }
}

#[test]
fn parity_inside_the_allowance_is_no_violation_and_outside_it_or_missing_is_one() {
    use crate::saturation_bench::parity_report::ParityOutcome;
    let inside = parity_row(ParityOutcome::Measured(parity_record(9.5e-6)));
    assert_eq!(inside.violation(), None);

    let outside = parity_row(ParityOutcome::Measured(parity_record(2.0e-5)));
    let reason = outside.violation().expect("ошибка математики выше допуска");
    assert!(
        reason.starts_with("look_parity_agx_bands:") && reason.contains("hue_sweep") && reason.contains("2.00e-5"),
        "{reason}"
    );

    let missing = parity_row(ParityOutcome::Unavailable {
        reason: "нет GPU".to_owned(),
    });
    assert!(missing.violation().expect("не измерено").contains("нет GPU"));
    // Цифра цены при этом есть: вердикт строки ok, а нарушение даёт именно паритет.
    assert_eq!(missing.verdict_word(), "ok");
}

#[test]
fn rounding_keeps_three_significant_digits_at_every_magnitude() {
    assert_eq!(round_to_three_significant(6.6667), 6.67);
    assert_eq!(round_to_three_significant(98.04), 98.0);
    assert_eq!(round_to_three_significant(0.60123), 0.601);
    assert_eq!(round_to_three_significant(1234.5), 1230.0);
    assert_eq!(round_to_three_significant(0.0), 0.0);
}

fn measured_row(name: &'static str) -> WorkloadRow {
    row(
        name,
        RowOutcome::Measured {
            measurement: measured(250.0),
        },
    )
}

/// Находка S2-02: компиляция пайплайна за прогон работы — своё нарушение (не «ошибка работы»), со своим словом.
#[test]
fn a_pipeline_compiled_during_the_run_fails_the_row_with_its_own_word_and_zero_does_not() {
    let mut compiled = measured_row("viewfinder");
    compiled.extras.pipelines_created_during_run = Some(1);
    assert_eq!(compiled.verdict_word(), "compiled_in_run");
    let reason = compiled.violation().expect("компиляция в окне — нарушение");
    assert!(
        reason.starts_with("viewfinder:") && reason.contains("создано пайплайнов: 1"),
        "{reason}"
    );
    assert!(compiled.is_measured(), "цифра у строки есть: это не провал работы");
    for clean in [Some(0), None] {
        let mut row = measured_row("viewfinder");
        row.extras.pipelines_created_during_run = clean;
        assert_eq!(row.violation(), None, "{clean:?}");
        assert_eq!(row.verdict_word(), "ok", "{clean:?}");
    }
}

/// Находка S2-03: член пары без картинки — нарушение `no_picture`; прочитанная, не прочитанная из-за сбоя или вне пар —
/// нет (сбой чтения — заметка, как и прежде).
#[test]
fn a_pair_member_without_a_picture_is_not_ok_and_other_picture_facts_are() {
    use crate::saturation_bench::pair_comparison::PairPicture;
    let mut missing = measured_row("look_product");
    missing.extras.pair_picture = PairPicture::NotGiven;
    assert_eq!(missing.verdict_word(), "no_picture");
    assert!(
        missing
            .violation()
            .is_some_and(|reason| reason.contains("картинку не отдаёт")),
        "{:?}",
        missing.violation()
    );
    // Картинка должна была быть, но не прочиталась — сравнения нет, строка тоже не `ok` (ревью 04a).
    let mut unread = measured_row("look_product");
    unread.extras.pair_picture = PairPicture::ReadFailed;
    assert_eq!(unread.verdict_word(), "picture_unread");
    assert!(
        unread
            .violation()
            .is_some_and(|reason| reason.contains("не удалось прочитать")),
        "{:?}",
        unread.violation()
    );
    for fine in [PairPicture::NotInPairs, PairPicture::Read] {
        let mut row = measured_row("look_product");
        row.extras.pair_picture = fine;
        assert_eq!((row.verdict_word(), row.violation()), ("ok", None), "{fine:?}");
    }
}

/// Пакет I: отличие пары сверх её ворот — нарушение `pair_gate` с числами; ворота в допуске или не проверенные — нет.
#[test]
fn a_pair_over_its_gate_is_not_ok_and_a_held_or_unchecked_gate_is() {
    use crate::saturation_bench::pair_comparison::PairGateCheck;
    let mut over = measured_row("plane_cut_plane_unshaded");
    over.extras.pair_gate = PairGateCheck::Exceeded {
        allowed_codes: 1,
        max_codes: 3,
    };
    assert_eq!(over.verdict_word(), "pair_gate");
    assert!(
        over.violation()
            .is_some_and(|reason| reason.contains("3 кодов при воротах пары 1")),
        "{:?}",
        over.violation()
    );
    assert!(over.is_measured(), "цифра у строки есть: это не провал работы");
    // Пакет J: ниже обязательного отличия, альфа двойника, пара с воротами без сравнения — тоже `pair_gate`, каждая со
    // своей причиной.
    for (failed, reason) in [
        (
            PairGateCheck::BelowMinimum {
                required_codes: 1,
                max_codes: 0,
            },
            "не меньше 1",
        ),
        (
            PairGateCheck::AlphaDiffers { max_alpha_delta: 2 },
            "альфа отличается на 2",
        ),
        (PairGateCheck::NotCompared, "сравнить не удалось"),
    ] {
        let mut row = measured_row("plane_cut_plane");
        row.extras.pair_gate = failed;
        assert_eq!(row.verdict_word(), "pair_gate", "{failed:?}");
        assert!(
            row.violation().is_some_and(|text| text.contains(reason)),
            "{failed:?}: {:?}",
            row.violation()
        );
    }
    for fine in [PairGateCheck::NotChecked, PairGateCheck::Held { max_codes: 1 }] {
        let mut row = measured_row("plane_cut_plane_unshaded");
        row.extras.pair_gate = fine;
        assert_eq!((row.verdict_word(), row.violation()), ("ok", None), "{fine:?}");
    }
}

/// Причины не прячут друг друга: компиляция, нет картинки и паритет — все в одном нарушении; слово — по важности.
#[test]
fn every_issue_of_a_measured_row_is_listed_and_the_compilation_names_the_verdict() {
    use crate::saturation_bench::pair_comparison::PairPicture;
    use crate::saturation_bench::parity_report::ParityOutcome;
    let mut row = measured_row("look_parity_agx_bands");
    row.extras.pipelines_created_during_run = Some(2);
    row.extras.pair_picture = PairPicture::NotGiven;
    row.extras.parity = Some(ParityOutcome::Unavailable {
        reason: "линейка не собралась".to_owned(),
    });
    let reason = row.violation().expect("нарушение");
    assert!(reason.contains("пайплайнов: 2"), "{reason}");
    assert!(reason.contains("картинку не отдаёт"), "{reason}");
    assert!(reason.contains("линейка не собралась"), "{reason}");
    assert_eq!(row.verdict_word(), "compiled_in_run");
    assert_eq!(row.measured_issues().len(), 2);
}

/// Скрипт ПК проваливает ТЕ ЖЕ слова, что выносит Rust (а не свою копию правила): каждое слово изъяна есть в его
/// таблице причин.
#[test]
fn the_pc_script_knows_every_word_of_a_distrusted_number() {
    let script = include_str!("../../../../scripts/smoke_checks_saturation.py");
    let table_start = script
        .find("DISTRUSTED_NUMBER_VERDICTS = {")
        .expect("в скрипте есть таблица слов");
    let table = &script[table_start
        ..script[table_start..]
            .find('}')
            .map_or(script.len(), |end| table_start + end)];
    for word in MeasuredRowIssue::WORDS {
        assert!(table.contains(&format!("\"{word}\":")), "скрипт не знает слово {word}");
    }
}
