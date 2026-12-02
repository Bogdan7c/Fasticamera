//! Интеграционные тесты стенда насыщения для стадий сессии 06 (`spatial_vf` и `spatial_pair_vf`).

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
use saturation_stage_support::{gpu_context_or_skip, run_entries_with};

#[test]
fn spatial_candidates_and_pairs_run_cleanly_on_gpu_bench_with_device_parity() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut entries = group_entries(WorkloadGroup::SpatialViewfinder);
    entries.extend(group_entries(WorkloadGroup::SpatialPairViewfinder));
    let summary = run_entries_with(&context, &entries, 80, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), entries.len());
    for row in &summary.rows {
        assert!(
            matches!(row.outcome, RowOutcome::Measured { .. }),
            "строка {} провалилась: outcome={:?}, parity={:?}",
            row.name,
            row.outcome,
            row.extras.stage_parity
        );
        if let Some(parity) = &row.extras.stage_parity {
            assert_eq!(parity.violation(), None, "{}: {parity:?}", row.name);
        }
        assert_eq!(row.extras.pipelines_created_during_run.unwrap_or(0), 0);
        if row.name.contains("_wav") || row.name.contains("_lc") || row.name.contains("_bil") {
            assert!(row.extras.gpu_memory.as_ref().unwrap().total_bytes() > 0);
        }
    }
}
