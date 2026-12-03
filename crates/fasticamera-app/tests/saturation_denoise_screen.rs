//! Интеграционные тесты группы `denoise_screen` стенда насыщения (сессия `08c`, решение `218`):
//! * каталог и сводка logcat укладываются в 4000-байтовый бюджет;
//! * все 7 A/B/A строк работают на GPU с `0` скомпилированных пайплайнов и ненулевым отчётом памяти;
//! * пошаговый паритет `stage_parity` (GPU `record_preview_grid` / `record_preview_raw` против CPU
//!   `resample_mosaic_area_box` + `run_fused_reference_frame` с `K_eff`) зелёный без NaN и сбоев памяти;
//! * близнецы `ds_ref` и `ds_ref2` совпадают бит-в-бит; 0 утечек объектов Vulkan.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use fasticamera::saturation_bench::catalog::{WorkloadGroup, expand_name, group_entries};
use fasticamera::saturation_bench::report::RowOutcome;
use fasticamera::saturation_bench::spatial_stage::DenoiseStageFactory;
use fasticamera::saturation_bench::stage_parity::StageParityOutcome;
use fasticamera::saturation_bench::summary::{summary_budget_bytes, worst_case_summary_bytes};
use saturation_stage_support::{gpu_context_or_skip, run_entries_with};

#[test]
fn denoise_screen_catalog_and_summary_fit_logcat_budget() {
    let entries = expand_name("denoise_screen").expect("группа denoise_screen существует");
    let names: Vec<&str> = entries.iter().map(|e| e.name).collect();
    assert_eq!(
        names,
        vec![
            "ds_ref",
            "ds_split_1080",
            "ds_fused_off",
            "ds_fused_chalf",
            "ds_fused_bil",
            "ds_fused_chalf3",
            "ds_ref2",
        ]
    );
    assert_eq!(group_entries(WorkloadGroup::DenoiseScreen).len(), 7);
    let worst_bytes = worst_case_summary_bytes(&entries);
    assert!(
        worst_bytes <= summary_budget_bytes(),
        "сводка {worst_bytes} > бюджета {}",
        summary_budget_bytes()
    );
}

#[test]
fn denoise_screen_group_runs_cleanly_with_parity_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let entries = group_entries(WorkloadGroup::DenoiseScreen);
    let summary = run_entries_with(&context, &entries, 80, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), 7);

    let mut parity_checked = 0_usize;
    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "строка {} провалилась: verdict={}, violation={:?}, outcome={:?}, parity={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.outcome,
            row.extras.stage_parity
        );
        assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
        assert!(
            row.extras.gpu_memory.as_ref().is_some_and(|m| m.total_bytes() > 0),
            "нет gpu_memory у {}",
            row.name
        );

        let is_screen_row = row.name.starts_with("ds_split_") || row.name.starts_with("ds_fused_");
        if is_screen_row {
            let Some(StageParityOutcome::Measured(record)) = &row.extras.stage_parity else {
                panic!("ожидался паритет у {}: {:?}", row.name, row.extras.stage_parity);
            };
            assert!(record.passed(), "{}: {record:?}", row.name);
            assert_eq!(record.over_tolerance, 0, "{}: {record:?}", row.name);
            assert_eq!(record.nan_samples, 0, "{}: {record:?}", row.name);
            assert_eq!(record.memory.total(), 0, "{}: {record:?}", row.name);
            if row.name.starts_with("ds_fused_") {
                assert!(record.folded_frames > 0, "нет сложений у {}", row.name);
            }
            parity_checked += 1;
        }
    }
    assert_eq!(parity_checked, 5, "должны быть проверены все 5 превью-строк");

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan"
    );
}
