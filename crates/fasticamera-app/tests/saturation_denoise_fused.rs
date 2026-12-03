//! Интеграционные тесты групп `denoise_fused` и `denoise_fused_video` (сессия `08b`).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use fasticamera::saturation_bench::catalog::{WorkloadGroup, group_entries};
use fasticamera::saturation_bench::report::RowOutcome;
use fasticamera::saturation_bench::spatial_stage::DenoiseStageFactory;
use fasticamera::saturation_bench::stage_parity::StageParityOutcome;
use saturation_stage_support::{gpu_context_or_skip, run_entries_with};

#[test]
fn denoise_fused_and_video_groups_run_cleanly_with_parity_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let mut entries = group_entries(WorkloadGroup::DenoiseFused);
    entries.extend(group_entries(WorkloadGroup::DenoiseFusedVideo));
    entries.extend(group_entries(WorkloadGroup::DenoiseFusedFast));
    entries.extend(group_entries(WorkloadGroup::DenoiseFusedVideoFast));
    let summary = run_entries_with(&context, &entries, 80, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), entries.len());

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

        let has_stage_parity =
            row.name.contains("fused_") || row.name.contains("_bilin_") || row.name.contains("_cr5_");
        if has_stage_parity {
            let Some(StageParityOutcome::Measured(record)) = &row.extras.stage_parity else {
                panic!("ожидался паритет у {}: {:?}", row.name, row.extras.stage_parity);
            };
            assert!(record.folded_frames > 0, "нет сложений у {}", row.name);
            assert_eq!(record.over_tolerance, 0, "{}: {record:?}", row.name);
            assert_eq!(record.nan_samples, 0, "{}: {record:?}", row.name);
            assert_eq!(record.memory.total(), 0, "{}: {record:?}", row.name);
            parity_checked += 1;
        }
    }
    assert_eq!(parity_checked, 15, "должны быть проверены все 15 слитых строк");

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan"
    );
}
