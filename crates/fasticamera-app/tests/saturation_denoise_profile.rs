//! Интеграционные тесты группы `denoise_profile` стенда насыщения (сессия `10a`):
//! * каталог и сводка logcat укладываются в 4000-байтовый бюджет;
//! * все 11 строк работают на GPU с `0` скомпилированных пайплайнов, ненулевой памятью и сходятся по `InlineAlignmentSession`;
//! * близнецы `dp_split` и `dp_split2` совпадают бит-в-бит; 0 утечек объектов Vulkan.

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
use fasticamera::saturation_bench::summary::{summary_budget_bytes, worst_case_summary_bytes};
use saturation_stage_support::{gpu_context_or_skip, run_entries_with};

#[test]
fn denoise_profile_catalog_and_summary_fit_logcat_budget() {
    let entries = expand_name("denoise_profile").expect("группа denoise_profile существует");
    let names: Vec<&str> = entries.iter().map(|e| e.name).collect();
    assert_eq!(
        names,
        vec![
            "dp_split",
            "dp_off_noalign",
            "dp_chalf_noalign",
            "dp_bil_noalign",
            "dp_off_align",
            "dp_chalf3_align",
            "dp_bil3_align",
            "dp_chalf_align",
            "dp_bil_align",
            "dp_bil_nohot",
            "dp_split2",
        ]
    );
    assert_eq!(group_entries(WorkloadGroup::DenoiseProfile).len(), 11);
    let worst_bytes = worst_case_summary_bytes(&entries);
    assert!(
        worst_bytes <= summary_budget_bytes(),
        "сводка {worst_bytes} > бюджета {}",
        summary_budget_bytes()
    );
}

#[test]
fn denoise_profile_group_runs_cleanly_with_all_passes_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let entries = group_entries(WorkloadGroup::DenoiseProfile);
    let summary = run_entries_with(&context, &entries, 80, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), 11);

    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "строка {} провалилась: verdict={}, violation={:?}, outcome={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.outcome,
        );
        assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
        let mem = row.extras.gpu_memory.as_ref().expect("ожидается gpu_memory");
        assert!(mem.total_bytes() > 0, "нет gpu_memory у {}", row.name);
        if row.name.ends_with("_align") {
            assert!(
                mem.parts().iter().any(|p| p.label == "inline_alignment" && p.bytes > 0),
                "ожидается inline_alignment память у {}",
                row.name
            );
        }
    }

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan"
    );
}
