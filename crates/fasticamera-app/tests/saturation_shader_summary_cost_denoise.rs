//! Группа `denoise_summary_cost` (flight-recorder 04) на ПК (RADV): цена «сводок стадий шумодава» на видеоцепочке `16b`.
//!
//! Что доказываем (результат, а не вызов):
//! * группа достижима по имени (`--saturation-workloads denoise_summary_cost`), порядок строк, бюджет строки logcat и пара
//!   «вариант → основа своей сцены» с воротами `BitExact` у каждой строки, кроме основ;
//! * ВСЕ строки группы проходят на GPU: картинка со сводками стадий шумодава совпадает с основой бит в бит (ворота пары) и
//!   ОТПЕЧАТОК ВСЕГО выхода (картинка, статистика AWB и память шумодава) тоже: сводка временной стадии не имеет права
//!   тронуть опорную память; 0 компиляций в кадре, 0 утечек объектов Vulkan;
//! * сводки действительно собирались: у строк со сводками шумодава в заметке отпечатка собраны кадры каждой стадии сцены и
//!   слова не нулевые; у 4K-сцены с временным слоем стадии `denoise_spatial` нет вовсе.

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

const EXPECTED_ROWS: [&str; 12] = [
    "dsc_1080p_plain",
    "dsc_1080p_grid4",
    "dsc_1080p_grid16",
    "dsc_1080p_grid32",
    "dsc_1080p_all_grid16",
    "dsc_4k_plain",
    "dsc_4k_grid4",
    "dsc_4k_grid16",
    "dsc_4k_grid32",
    "dsc_4k_all_grid16",
    "dsc_1080p_plain_again",
    "dsc_4k_plain_again",
];

/// Заметка отпечатка строки (то, что видно на телефоне).
fn digest_note(row: &WorkloadRow) -> String {
    match row.digest.as_ref() {
        Some(DigestOutcome::Computed { frame_note, .. }) => frame_note.clone().unwrap_or_default(),
        Some(DigestOutcome::Unavailable { reason }) => reason.clone(),
        None => String::new(),
    }
}

/// Общий отпечаток выхода строки (`None` — отпечатка нет).
fn combined_digest(row: &WorkloadRow) -> Option<String> {
    match row.digest.as_ref() {
        Some(DigestOutcome::Computed { combined, .. }) => Some(combined.clone()),
        _ => None,
    }
}

/// Итог стадии из заметки: `<вариант>/<зон>z/<кадров>f/sum<слов>` в виде четырёх чисел и варианта.
#[derive(Debug, PartialEq, Eq)]
struct StageNote {
    variant: String,
    zones: u64,
    frames: u64,
    word_sum: u64,
}

/// Читает итог стадии `stage` (`denoise_hot`, ...) из заметки; `None` — стадии в заметке нет.
fn stage_note(note: &str, stage: &str) -> Option<StageNote> {
    let value = note
        .split(';')
        .find_map(|part| part.strip_prefix(&format!("{stage}=")))?;
    let mut fields = value.split('/');
    let variant = fields.next()?.to_owned();
    let zones = fields.next()?.strip_suffix('z')?.parse().ok()?;
    let frames = fields.next()?.strip_suffix('f')?.parse().ok()?;
    let word_sum = fields.next()?.strip_prefix("sum")?.parse().ok()?;
    Some(StageNote {
        variant,
        zones,
        frames,
        word_sum,
    })
}

#[test]
fn group_is_reachable_by_name_keeps_its_order_fits_one_line_and_pairs_every_variant_with_its_plain_row() {
    let entries = expand_name("denoise_summary_cost").expect("группа достижима по имени для --saturation-workloads");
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
        // Остальные строки сравниваются с основой СВОЕЙ сцены (`dsc_1080p_*` или `dsc_4k_*`) бит в бит.
        let scene = if name.starts_with("dsc_1080p_") {
            "dsc_1080p"
        } else {
            "dsc_4k"
        };
        let pair = pair_of_variant(name).unwrap_or_else(|| panic!("{name}: нет пары с основой"));
        assert_eq!(pair.reference, format!("{scene}_plain"), "{name}");
        assert_eq!(pair.gate, PairGate::BitExact, "{name}");
    }
}

#[test]
fn every_row_runs_on_gpu_with_bit_exact_pictures_identical_outputs_collected_stages_and_no_leaks() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let entries = group_entries(WorkloadGroup::DenoiseSummaryCost);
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
        let measurement = row.measurement().expect("измеренная строка");
        let passes: Vec<String> = measurement
            .passes
            .iter()
            .map(|pass| format!("{}={:.3}", pass.label, pass.median_ms))
            .collect();
        eprintln!(
            "{}: {:?} мс/кадр; проходы мс {}; {note}",
            row.name,
            measurement.frame_cost_ms,
            passes.join(" ")
        );
        if row.name.ends_with("_plain") {
            assert_eq!(row.extras.pair_gate, PairGateCheck::NotChecked, "{}", row.name);
        } else {
            assert_eq!(
                row.extras.pair_gate,
                PairGateCheck::Held { max_codes: 0 },
                "{}: картинка со сводками обязана совпасть с основой бит в бит",
                row.name
            );
        }

        let collects_denoise = row.name.contains("_grid") || row.name.contains("_all_grid");
        let stages = ["denoise_hot", "denoise_temporal", "denoise_readout", "denoise_spatial"];
        if !collects_denoise {
            assert!(
                !note.contains("denoise_summary="),
                "{}: основа без сводок: {note}",
                row.name
            );
            continue;
        }
        let scene_has_spatial = row.name.starts_with("dsc_1080p_");
        for stage in stages {
            let parsed = stage_note(&note, stage).unwrap_or_else(|| panic!("{}: нет стадии {stage}: {note}", row.name));
            if stage == "denoise_spatial" && !scene_has_spatial {
                // 4K только с временным слоем: пространственной стадии нет — ни кадров, ни слов, ни близнеца.
                assert_eq!(
                    (parsed.frames, parsed.word_sum, parsed.variant.as_str()),
                    (0, 0, "none"),
                    "{}: у сцены без пространственного слоя собрана стадия {stage}: {note}",
                    row.name
                );
                continue;
            }
            assert!(parsed.frames > 0, "{}: стадия {stage} не собиралась: {note}", row.name);
            assert!(parsed.zones > 0, "{}: у стадии {stage} нет зон: {note}", row.name);
            if stage != "denoise_hot" {
                assert!(
                    parsed.word_sum > 0,
                    "{}: слова стадии {stage} нулевые: {note}",
                    row.name
                );
            }
        }
        if scene_has_spatial {
            let spatial = stage_note(&note, "denoise_spatial").unwrap();
            assert_eq!(
                spatial.variant, "chroma_half_3x3",
                "{}: продуктовый вариант: {note}",
                row.name
            );
        }
    }

    // Отпечаток ВСЕГО выхода (картинка, статистика AWB, память шумодава) варианта равен отпечатку основы своей сцены:
    // сводка временной стадии не тронула опорную память, а не только картинку.
    for row in &summary.rows {
        if row.name.ends_with("_plain") {
            continue;
        }
        let scene = if row.name.starts_with("dsc_1080p_") {
            "dsc_1080p_plain"
        } else {
            "dsc_4k_plain"
        };
        let plain = summary.rows.iter().find(|candidate| candidate.name == scene).unwrap();
        assert_eq!(
            combined_digest(row),
            combined_digest(plain),
            "{}: отпечаток выхода со сводками отличается от основы {scene}",
            row.name
        );
        assert!(combined_digest(row).is_some(), "{}: отпечатка нет", row.name);
    }
    // Суммы счётчиков `temporal` и `readout` не зависят от сетки зон (зоны делят одни и те же ячейки): при 4×4, 16×16 и
    // 32×32 одной сцены они равны. Расхождение значило бы, что зоны теряют или дублируют ячейки.
    for scene in ["dsc_1080p", "dsc_4k"] {
        for stage in ["denoise_temporal", "denoise_readout"] {
            let sums: Vec<(String, u64)> = ["grid4", "grid16", "grid32"]
                .iter()
                .map(|grid| {
                    let name = format!("{scene}_{grid}");
                    let row = summary.rows.iter().find(|row| row.name == name).unwrap();
                    let parsed = stage_note(&digest_note(row), stage).unwrap();
                    (name, parsed.word_sum)
                })
                .collect();
            assert!(
                sums.iter().all(|(_, sum)| *sum == sums[0].1),
                "{scene}: сумма слов {stage} зависит от сетки зон: {sums:?}"
            );
        }
    }
    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "утечки объектов Vulkan в denoise_summary_cost"
    );
}
