//! Группа `shader_summary_cost` (flight-recorder 01a) на ПК (RADV): цена «сводки шейдера» видео-хвоста.
//!
//! Что доказываем (результат, а не вызов):
//! * группа достижима по имени (`--saturation-workloads shader_summary_cost`), порядок строк и бюджет строки logcat;
//! * у строк `*_both_*` включены ОБЕ сводки (хвоста и уровней): уровни собираются у переднего прохода (без шумодава) и у
//!   первого прохода шумодава (с ним), суммы полей уровней не нулевые;
//! * ВСЕ строки группы проходят на GPU: ворота `BitExact` пар «вариант со сводкой / повтор основы против основы» (картинка
//!   со сводкой побитово равна обычной, на 1080p и 4K, без шумодава и с продуктовым шумодавом), 0 компиляций в кадре,
//!   0 утечек объектов Vulkan;
//! * у строк со сбором сводка действительно собиралась (кадры собраны, суммы полей в заметке отпечатка не нулевые), у
//!   строки «выключено в заголовке» — нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use fasticamera::saturation_bench::catalog::{WorkloadGroup, expand_name, group_entries};
use fasticamera::saturation_bench::compare_pairs::{PairGate, pair_of_variant};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::pair_comparison::PairGateCheck;
use fasticamera::saturation_bench::report::{RowOutcome, WorkloadRow};
use fasticamera::saturation_bench::spatial_stage::DenoiseStageFactory;
use fasticamera::saturation_bench::summary::{summary_budget_bytes, worst_case_summary_bytes};
use saturation_stage_support::{gpu_context_or_skip, run_entries_with};

const EXPECTED_ROWS: [&str; 21] = [
    "scs_1080p_off_plain",
    "scs_1080p_off_disabled",
    "scs_1080p_off_grid4",
    "scs_1080p_off_grid16",
    "scs_1080p_off_both_grid4",
    "scs_1080p_off_both_grid16",
    "scs_4k_off_plain",
    "scs_4k_off_disabled",
    "scs_4k_off_grid4",
    "scs_4k_off_grid16",
    "scs_4k_off_both_grid4",
    "scs_4k_off_both_grid16",
    "scs_1080p_full_plain",
    "scs_1080p_full_disabled",
    "scs_1080p_full_grid4",
    "scs_1080p_full_grid16",
    "scs_1080p_full_both_grid4",
    "scs_1080p_full_both_grid16",
    "scs_1080p_off_plain_again",
    "scs_4k_off_plain_again",
    "scs_1080p_full_plain_again",
];

/// Заметка отпечатка строки (то, что видно на телефоне).
fn digest_note(row: &WorkloadRow) -> String {
    match row.digest.as_ref() {
        Some(DigestOutcome::Computed { frame_note, .. }) => frame_note.clone().unwrap_or_default(),
        Some(DigestOutcome::Unavailable { reason }) => reason.clone(),
        None => String::new(),
    }
}

/// Число после `<name>=` в заметке (`None` — поля нет).
fn note_value(note: &str, name: &str) -> Option<u64> {
    note.split(';')
        .find_map(|part| part.strip_prefix(&format!("{name}=")))
        .and_then(|value| value.parse().ok())
}

#[test]
fn group_is_reachable_by_name_keeps_its_order_fits_one_line_and_pairs_every_variant_with_its_plain_row() {
    let entries = expand_name("shader_summary_cost").expect("группа достижима по имени для --saturation-workloads");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name).collect();
    assert_eq!(names, EXPECTED_ROWS);
    let worst = worst_case_summary_bytes(&entries);
    assert!(
        worst <= summary_budget_bytes(),
        "сводка {worst} байт больше бюджета строки {}",
        summary_budget_bytes()
    );
    for name in names {
        if name.ends_with("_plain") {
            assert!(
                pair_of_variant(name).is_none(),
                "{name}: основа ни с чем не сравнивается"
            );
            continue;
        }
        // Остальные строки сравниваются с основой СВОЕГО режима бит в бит (режим — префикс до последнего `_`).
        let config = name
            .rsplit_once("_plain_again")
            .map_or_else(|| name.rsplit_once('_').unwrap().0, |(prefix, _)| prefix);
        // Строки обеих сводок (`<режим>_both_grid4`) сравниваются с основой того же режима.
        let config = config.strip_suffix("_both").unwrap_or(config);
        let pair = pair_of_variant(name).unwrap_or_else(|| panic!("{name}: нет пары с основой"));
        assert_eq!(pair.reference, format!("{config}_plain"), "{name}");
        assert_eq!(pair.gate, PairGate::BitExact, "{name}");
    }
}

#[test]
fn every_row_runs_on_gpu_with_bit_exact_pictures_collected_summaries_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let entries = group_entries(WorkloadGroup::ShaderSummaryCost);
    let summary = run_entries_with(&context, &entries, 120, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), entries.len());

    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "{} провалилась: verdict={}, violation={:?}, pair_gate={:?}, note={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.extras.pair_gate,
            digest_note(row),
        );
        assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
        assert_eq!(
            row.extras.pipelines_created_during_run,
            Some(0),
            "{}: компиляции в кадре",
            row.name
        );
        let note = digest_note(row);
        eprintln!("{}: {note}", row.name);
        // Все варианты и повторы основы СРАВНИЛИСЬ с основой своего режима и совпали бит в бит (ноль кодов): «не
        // сравнилось» ворота не проходят, поэтому здесь только `Held { 0 }`, а основа — без ворот.
        if row.name.ends_with("_plain") {
            assert_eq!(row.extras.pair_gate, PairGateCheck::NotChecked, "{}", row.name);
        } else {
            assert_eq!(
                row.extras.pair_gate,
                PairGateCheck::Held { max_codes: 0 },
                "{}: картинка со сводкой обязана совпасть с основой бит в бит",
                row.name
            );
        }
        if row.name.ends_with("_grid4") || row.name.ends_with("_grid16") {
            assert!(
                note_value(&note, "summary_frames").is_some_and(|frames| frames > 0),
                "{}: сводка не собиралась: {note}",
                row.name
            );
            // Естественная сцена: в кадре есть яркость, значит сумма яркости зон не нулевая.
            assert!(
                note_value(&note, "luma_q1023_sum").is_some_and(|sum| sum > 0),
                "{}: яркость сводки нулевая: {note}",
                row.name
            );
            if row.name.contains("_both_") {
                // Сводка уровней: передний проход (без шумодава) или первый проход шумодава (с ним) считал её же кадры.
                for field in ["level_q1023_sum", "shading_gain_q256_sum"] {
                    assert!(
                        note_value(&note, field).is_some_and(|sum| sum > 0),
                        "{}: поле уровней {field} нулевое или не собиралось: {note}",
                        row.name
                    );
                }
                assert!(
                    note_value(&note, "front_summary_frames").is_some_and(|frames| frames > 0),
                    "{}: сводка уровней не собиралась: {note}",
                    row.name
                );
            } else {
                assert!(
                    !note.contains("front_summary="),
                    "{}: сводка уровней выключена: {note}",
                    row.name
                );
            }
        } else if row.name.ends_with("_disabled") {
            assert_eq!(
                note_value(&note, "summary_frames"),
                Some(0),
                "{}: при выключенном заголовке собирать нечего: {note}",
                row.name
            );
        } else {
            assert!(
                !note.contains("tail_summary=") && !note.contains("front_summary="),
                "{}: основа без сводки: {note}",
                row.name
            );
        }
    }
    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в shader_summary_cost"
    );
}
