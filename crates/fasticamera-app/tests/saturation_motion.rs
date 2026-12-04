//! Группа `motion_align` стенда насыщения на GPU ПК (RADV, полная validation).
//!
//! Проверяет весь контракт для `05b` (плюс облегчённую строку видоискателя `ma_vf_preview` сессии `09`):
//! * каталог раскрывает `motion_align` в 8 строк (`ma_vf_ctf`, `ma_vf_full`, `ma_vf_pyr`,
//!   `ma_vid_ctf`, `ma_vid_full`, `ma_vid_pyr`, `ma_vf_preview`, `ma_vf_ctf2`) и сводка с дайджестами укладывается в бюджет logcat;
//! * на настоящем GPU все 8 строк измеряются со статусом `ok`, `compiled_in_run == 0`, ненулевой памятью GPU,
//!   паритетом на устройстве `pass` у 6 строк совмещения и одинаковым отпечатком близнецов `ma_vf_ctf` / `ma_vf_ctf2`;
//! * после прогона нет ошибок Vulkan validation и утечек живых объектов.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

mod saturation_stage_support;

use fasticamera::gpu_services::ValidationState;
use fasticamera::saturation_bench::catalog::{WorkloadGroup, expand_name, group_entries};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::inputs::{LookSummary, SensorSource};
use fasticamera::saturation_bench::report::{RenderActivity, RenderSilence, RowOutcome};
use fasticamera::saturation_bench::stage_parity::StageParityOutcome;
use fasticamera::saturation_bench::summary::{
    CameraSilence, SUMMARY_BUDGET_WITH_DIGESTS_BYTES, SummaryHeader, build_summary, summary_budget_bytes,
    worst_case_summary_bytes,
};
use fasticamera::saturation_bench::temporal_stage::TemporalStageFactory;
use saturation_stage_support::{gpu_context_or_skip, row, run_entries_with};

#[test]
fn motion_align_catalog_and_summary_fit_logcat_budget() {
    let entries = expand_name("motion_align").expect("группа motion_align существует");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name).collect();
    assert_eq!(
        names,
        vec![
            "ma_vf_ctf",
            "ma_vf_full",
            "ma_vf_pyr",
            "ma_vid_ctf",
            "ma_vid_full",
            "ma_vid_pyr",
            "ma_vf_preview",
            "ma_vf_ctf2",
        ]
    );
    assert_eq!(group_entries(WorkloadGroup::MotionAlign).len(), 8);
    let worst_bytes = worst_case_summary_bytes(&entries);
    assert!(
        worst_bytes <= summary_budget_bytes(),
        "сводка {worst_bytes} > бюджета {}",
        summary_budget_bytes()
    );
}

#[test]
fn motion_align_group_runs_on_gpu_with_zero_leaks_stage_parity_and_twin_digest_match() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let entries = expand_name("motion_align").unwrap();

    let summary = run_entries_with(&context, &entries, 180, Box::new(TemporalStageFactory));
    assert!(!summary.cancelled);
    assert_eq!(context.validation_report().errors, 0, "ошибки validation");
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");

    for entry in &entries {
        let r = row(&summary, entry.name);
        assert_eq!(r.verdict_word(), "ok", "{}: вердикт {:?}", r.name, r.outcome);
        assert_eq!(
            r.extras.pipelines_created_during_run,
            Some(0),
            "{}: компиляция в прогоне",
            r.name
        );
        let mem = r.extras.gpu_memory.as_ref().expect("память GPU учтена");
        assert!(mem.total_bytes() > 0, "{}: нулевая память GPU", r.name);
        if let RowOutcome::Measured { ref measurement } = r.outcome {
            assert!(measurement.measured_frames > 0, "{}: нет кадров", r.name);
            let cost = measurement.frame_cost_ms.unwrap_or(0.0);
            let mib = mem.total_bytes() as f64 / (1024.0 * 1024.0);
            println!(
                "PC {}: cost={:.2} ms ({:.1} fps), vram={:.1} MiB, passes={:?}, digest={:?}",
                r.name,
                cost,
                measurement.frames_per_second.unwrap_or(0.0),
                mib,
                measurement.passes,
                r.digest.as_ref().map(DigestOutcome::compact),
            );
        }

        if entry.name.ends_with("_pyr") {
            assert!(
                r.extras.stage_parity.is_none(),
                "{}: у пирамиды не должно быть stage_parity",
                r.name
            );
        } else {
            let parity = match r.extras.stage_parity.as_ref() {
                Some(StageParityOutcome::Measured(rec)) => rec,
                other => panic!("{}: ожидался измеренный stage_parity, получили {other:?}", r.name),
            };
            assert!(parity.passed(), "{}: паритет не прошёл: {parity:?}", r.name);
            assert_eq!(parity.over_tolerance, 0);
            assert_eq!(parity.nan_samples, 0);
            assert_eq!(parity.decision_mismatches, 0);
        }
    }

    let d1 = row(&summary, "ma_vf_ctf").digest.as_ref().map(DigestOutcome::compact);
    let d2 = row(&summary, "ma_vf_ctf2").digest.as_ref().map(DigestOutcome::compact);
    assert!(d1.is_some() && d1 != Some("-"));
    assert_eq!(d1, d2, "близнецы ma_vf_ctf и ma_vf_ctf2 разошлись");

    // Проверяем финальный JSON сводки с дайджестами, памятью и паритетом.
    let header = SummaryHeader {
        validation: ValidationState::Enabled,
        sensor: SensorSource::Fallback {
            reason: "тест ПК".to_owned(),
        },
        look: LookSummary {
            preset: "As Eye".to_owned(),
            tone_base: look_contract::ToneBaseModel::Agx,
        },
        camera: CameraSilence::ClosedByScenario,
        requested: entries.iter().map(|e| e.name).collect(),
        warmup_ms: 100,
        measure_ms: 180,
        frames_in_flight: 2,
        render_tolerance_frames: 5,
    };
    let silence = RenderSilence::Observed {
        before: RenderActivity::default(),
        after: RenderActivity::default(),
        delta: RenderActivity::default(),
    };
    let json = build_summary(&header, &summary, &silence);
    let json_text = serde_json::to_string(&json).unwrap();
    assert!(
        json_text.len() <= SUMMARY_BUDGET_WITH_DIGESTS_BYTES,
        "сводка с дайджестами {} > {}",
        json_text.len(),
        SUMMARY_BUDGET_WITH_DIGESTS_BYTES
    );
    assert_eq!(json["stage_parity_expected"], 6);
    assert_eq!(json["gpu_memory_expected"], 8);
    assert!(json.get("digests").is_some(), "дайджесты должны помещаться в summary");
}
