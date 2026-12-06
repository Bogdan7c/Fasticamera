//! Интеграционные тесты групп `video_chain_16b`, `video_lut_parity` и ворот `color_lut_video` (сессия `16b`):
//! * каталоги и сводки logcat укладываются в 4000-байтовый бюджет;
//! * все строки `video_chain_16b` и `video_lut_parity` выполняются на GPU (RADV) с 0 компиляций в кадре,
//!   ненулевой памятью `video_fast_isp`, прохождением всех `PairGate` и 0 утечек объектов Vulkan;
//! * ворота `cl_lut65_2_ha` и `cl_lut65_2_ha_fused` (`<= 60` кодов) проходят на RADV с 0 утечек.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use fasticamera::saturation_bench::catalog::{WorkloadGroup, expand_name, group_entries};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::report::{RowOutcome, WorkloadRow};
use fasticamera::saturation_bench::spatial_stage::DenoiseStageFactory;
use fasticamera::saturation_bench::summary::{summary_budget_bytes, worst_case_summary_bytes};
use saturation_stage_support::{gpu_context_or_skip, run_entries_with};

fn digest_note(row: &WorkloadRow) -> Option<&str> {
    match row.digest.as_ref()? {
        DigestOutcome::Computed { frame_note, .. } => frame_note.as_deref(),
        DigestOutcome::Unavailable { reason } => Some(reason.as_str()),
    }
}

#[test]
fn video_16b_catalogs_and_summaries_fit_logcat_budget() {
    let vc = expand_name("video_chain_16b").expect("группа video_chain_16b существует");
    let vc_names: Vec<&str> = vc.iter().map(|e| e.name).collect();
    assert_eq!(
        vc_names,
        vec![
            "vc16b_4k_isp_only",
            "vc16b_4k_isp_stab",
            "vc16b_4k60_full",
            "vc16b_4k30_full",
            "vc16b_1080p_full",
            "vc16b_4k_isp_only_again",
        ]
    );

    let vlp = expand_name("video_lut_parity").expect("группа video_lut_parity существует");
    let vlp_names: Vec<&str> = vlp.iter().map(|e| e.name).collect();
    assert_eq!(
        vlp_names,
        vec![
            "vlp_agx_exact",
            "vlp_agx_dual65",
            "vlp_aces_exact",
            "vlp_aces_dual65",
            "vlp_filmic_exact",
            "vlp_filmic_dual65",
            "vlp_legacy_exact",
            "vlp_legacy_dual65",
        ]
    );

    for (label, entries) in [("video_chain_16b", vc), ("video_lut_parity", vlp)] {
        let worst = worst_case_summary_bytes(&entries);
        assert!(
            worst <= summary_budget_bytes(),
            "{label}: сводка {worst} > бюджета {}",
            summary_budget_bytes()
        );
    }
}

#[test]
fn video_chain_16b_and_video_lut_parity_run_cleanly_on_gpu_with_gates_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    for (label, group) in [
        ("video_chain_16b", WorkloadGroup::VideoChain16b),
        ("video_lut_parity", WorkloadGroup::VideoLutParity),
    ] {
        let entries = group_entries(group);
        let summary = run_entries_with(&context, &entries, 120, Box::new(DenoiseStageFactory));
        assert_eq!(summary.rows.len(), entries.len(), "{label}");

        for row in &summary.rows {
            assert_eq!(
                row.verdict_word(),
                "ok",
                "{label} строка {} провалилась: verdict={}, violation={:?}, outcome={:?}",
                row.name,
                row.verdict_word(),
                row.violation(),
                row.outcome,
            );
            assert!(matches!(row.outcome, RowOutcome::Measured { .. }), "{}", row.name);
            assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
            let mem = row.extras.gpu_memory.as_ref().expect("ожидается gpu_memory");
            assert!(
                mem.parts().iter().any(|p| p.label == "video_fast_isp" && p.bytes > 0),
                "{} должна отчитываться о памяти video_fast_isp: {:?}",
                row.name,
                mem.parts()
            );
            if let RowOutcome::Measured { ref measurement } = row.outcome {
                eprintln!(
                    "[{label}] {}: frame_cost_ms={:?}, measured={}, passes={:?}, pair_gate={:?}, diff_note={:?}, mem_total={} B",
                    row.name,
                    measurement.frame_cost_ms,
                    measurement.measured_frames,
                    measurement
                        .passes
                        .iter()
                        .map(|p| (p.label, p.p95_ms))
                        .collect::<Vec<_>>(),
                    row.extras.pair_gate,
                    digest_note(row),
                    mem.total_bytes(),
                );
            }
        }
    }

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в video_chain_16b/video_lut_parity"
    );
}

#[test]
fn color_lut_video_tightened_gates_pass_cleanly_on_gpu() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let entries = group_entries(WorkloadGroup::ColorLutVideo);
    let summary = run_entries_with(&context, &entries, 150, Box::new(DenoiseStageFactory));
    assert_eq!(summary.rows.len(), entries.len());

    for row in &summary.rows {
        assert_eq!(
            row.verdict_word(),
            "ok",
            "color_lut_video {} провалилась: verdict={}, violation={:?}, pair_gate={:?}, note={:?}",
            row.name,
            row.verdict_word(),
            row.violation(),
            row.extras.pair_gate,
            digest_note(row),
        );
        if let RowOutcome::Measured { ref measurement } = row.outcome {
            eprintln!(
                "[color_lut_video] {}: frame_cost_ms={:?}, pair_gate={:?}, diff_note={:?}",
                row.name,
                measurement.frame_cost_ms,
                row.extras.pair_gate,
                digest_note(row),
            );
        }
    }

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в color_lut_video"
    );
}
