//! Стенд насыщения: налог разреза уровней и строки со стадией над мозаикой (план `denoise`, сессия 05, пакет G1) на
//! настоящем GPU ПК (RADV, полная validation).
//!
//! Что проверяется (результат, а не вызов):
//! * группа `plane_cut` (слитый → плоскость → слитый) меряется через раннер: у каждой строки цифра и вердикт `ok`, ни
//!   одного пайплайна за прогон, проходы плоскости — `front_pass` и `isp-end`; пара «плоскость → слитый» сравнилась и
//!   отличие не больше 1 разряда 10 бит; двойник слитого совпал бит в бит; память GPU — известные размеры буферов;
//! * строки со стадией (учебное «эхо» с памятью) на обоих хозяевах — видоискателе через плоскость (4096×3072) и V4
//!   (4096×2304): проход `mosaic_stage` в журнале, память стадии в учёте, серия кадров в памяти; отпечаток после
//!   сброса и 16 кадров ОДИН И ТОТ ЖЕ при окнах разной длины, хотя кадров в окнах разное число;
//! * сам механизм: без кадров отпечатка выход окна зависит от его длины (иначе проверка выше была бы пустой);
//! * стадия, которой нет в фабрике, — провал сборки с причиной.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use camera_contract::geometry::PixelSize;
use fasticamera::saturation_bench::bench_stage::StageChoice;
use fasticamera::saturation_bench::catalog::{
    BenchScene, CatalogEntry, WorkloadGroup, WorkloadKind, find_entry, group_entries,
};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::inputs::PipelineKind;
use fasticamera::saturation_bench::report::{FailureKind, RowOutcome, RunSummary, WorkloadRow};
use fasticamera::saturation_bench::summary::gpu_memory_rows;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::saturation::{CancelToken, SaturationBench, WorkloadDigest};
use isp_vulkan::saturation::{
    BenchFrames, DigestRecipe, HostedStage, PlaneViewfinderSaturation, PlaneViewfinderSaturationConfig, SequenceConfig,
    ViewfinderSaturationConfig,
};
use saturation_stage_support::{
    ECHO_MEMORY_PART, ECHO_STAGE, EchoBenchStage, PASSTHROUGH_STAGE, bench_window, gpu_context_or_skip, product_inputs,
    row, run_entries,
};

/// Отпечаток строки: части `метка → hex` и заметка о кадре.
fn digest_of(summary: &RunSummary, name: &str) -> (Vec<(&'static str, String)>, String) {
    match row(summary, name)
        .digest
        .as_ref()
        .unwrap_or_else(|| panic!("{name}: нет дайджеста"))
    {
        DigestOutcome::Computed { parts, frame_note, .. } => (
            parts.iter().map(|part| (part.label, part.digest.clone())).collect(),
            frame_note.clone().unwrap_or_default(),
        ),
        DigestOutcome::Unavailable { reason } => panic!("{name}: дайджест недоступен: {reason}"),
    }
}

/// Число после метки `label` в заметке пары (`Δ≥1: N`).
fn number_after(note: &str, label: &str) -> u64 {
    note.split(label)
        .nth(1)
        .and_then(|after| after.split(|symbol: char| !symbol.is_ascii_digit()).next())
        .and_then(|digits| digits.parse().ok())
        .unwrap_or_else(|| panic!("в заметке нет «{label}»: {note}"))
}

fn measured(row: &WorkloadRow) -> &fasticamera::saturation_bench::report::Measurement {
    match &row.outcome {
        RowOutcome::Measured { measurement } => measurement,
        other => panic!("{}: нет цифры: {other:?}", row.name),
    }
}

fn pass_labels(row: &WorkloadRow) -> Vec<&'static str> {
    measured(row).passes.iter().map(|pass| pass.label).collect()
}

fn memory_part(row: &WorkloadRow, label: &str) -> u64 {
    row.extras
        .gpu_memory
        .as_ref()
        .unwrap_or_else(|| panic!("{}: память не учтена", row.name))
        .part(label)
        .unwrap_or_else(|| panic!("{}: нет доли памяти {label}", row.name))
}

/// Упакованный RAW10 4096×3072 (шаг строки 5120 байт).
const RAW10_VIEWFINDER_FRAME_BYTES: u64 = 5120 * 3072;
/// Плоскость f32 4096×3072.
const VIEWFINDER_PLANE_BYTES: u64 = 4096 * 3072 * 4;

#[test]
fn plane_cut_group_measures_interleaved_with_passes_memory_and_a_small_picture_difference() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let entries = group_entries(WorkloadGroup::PlaneCut);
    let names: Vec<&str> = entries.iter().map(|entry| entry.name).collect();
    assert_eq!(
        names,
        [
            "plane_cut_fused",
            "plane_cut_plane",
            "plane_cut_fused_again",
            "plane_cut_fused_unshaded",
            "plane_cut_plane_unshaded",
            "plane_cut_fused_unshaded_again",
        ],
        "основа → новое → основа, с картой теней и без неё"
    );

    let summary = run_entries(&context, &entries, 300);

    println!(
        "\nНалог разреза на {} (validation FULL):",
        context.capabilities().device_name
    );
    for row in &summary.rows {
        let measurement = measured(row);
        assert_eq!(row.verdict_word(), "ok", "{}: {:?}", row.name, row.violation());
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
        let passes: Vec<String> = measurement
            .passes
            .iter()
            .map(|pass| format!("{} {:.3}", pass.label, pass.median_ms))
            .collect();
        println!(
            "  {} — {:?} мс/кадр, проходы (медиана, мс): {}",
            row.name,
            measurement.frame_cost_ms,
            passes.join("; ")
        );
    }
    for triple in TRIPLES {
        assert_triple(&summary, triple);
    }
    // На ПК у входов стенда нет калибровки камеры (карта и так «не применялась»): тройка «без карты» обязана дать ТЕ ЖЕ
    // картинки, что тройка продукта, — опыт выключает только виньетирование и ничего больше не трогает.
    for (shaded, unshaded) in TRIPLES[0].into_iter().zip(TRIPLES[1]) {
        assert_eq!(
            digest_of(&summary, shaded).0,
            digest_of(&summary, unshaded).0,
            "{shaded} и {unshaded}: без калибровки картинки обязаны совпасть"
        );
    }
    let rows = gpu_memory_rows(&summary);
    assert_eq!(rows.len(), 6, "{rows:?}");
    println!("  память GPU, МиБ: {rows:?}");

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "всё освобождено"
    );
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}

#[test]
fn plane_cut_awb_group_matches_fused_with_awb_statistics_and_reports_pass_times_and_memory() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let entries = group_entries(WorkloadGroup::PlaneCutAwb);
    let names: Vec<&str> = entries.iter().map(|entry| entry.name).collect();
    assert_eq!(names, ["pca_fused", "pca_split", "pca_fused_again"]);

    let summary = run_entries(&context, &entries, 300);

    for row in &summary.rows {
        assert_eq!(row.verdict_word(), "ok", "{}: {:?}", row.name, row.violation());
        assert_eq!(row.extras.pipelines_created_during_run, Some(0), "{}", row.name);
    }
    assert_eq!(pass_labels(row(&summary, "pca_fused")), ["isp-end"]);
    assert_eq!(pass_labels(row(&summary, "pca_split")), ["front_pass", "isp-end"]);
    assert_eq!(pass_labels(row(&summary, "pca_fused_again")), ["isp-end"]);

    // Пара «разделённый продукт → слитый продукт»: ≤ 1 кода 10 бит; двойник основы → бит в бит.
    let (_, split_note) = digest_of(&summary, "pca_split");
    assert!(split_note.contains("diff_vs=pca_fused:"), "{split_note}");
    assert_eq!(number_after(&split_note, "Δ≥2: "), 0, "{split_note}");
    let (fused_parts, _) = digest_of(&summary, "pca_fused");
    let (again_parts, again_note) = digest_of(&summary, "pca_fused_again");
    assert_eq!(fused_parts, again_parts);
    assert!(again_note.contains("diff_vs=pca_fused:"), "{again_note}");
    assert_eq!(number_after(&again_note, "Δ≥1: "), 0, "{again_note}");

    // Память GPU разделённого прохода: RAW10 + плоскость f32 + картинка выхода.
    let split = row(&summary, "pca_split");
    assert_eq!(memory_part(split, "raw_frames"), RAW10_VIEWFINDER_FRAME_BYTES);
    assert_eq!(memory_part(split, "normalized_plane"), VIEWFINDER_PLANE_BYTES);
    let image = memory_part(split, "viewfinder_image");
    assert!(image == 2048 * 1536 * 4 || image == 2048 * 1536 * 8, "{image}");

    let rows = gpu_memory_rows(&summary);
    assert_eq!(rows.len(), 3, "{rows:?}");

    context.wait_idle().unwrap();
    assert_eq!(
        context.live_objects().differences_from(&baseline),
        Vec::new(),
        "всё освобождено"
    );
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}

/// Тройки налога разреза: «слитый → плоскость → слитый» с картой теней продукта и с картой, выключенной в параметрах.
const TRIPLES: [[&str; 3]; 2] = [
    ["plane_cut_fused", "plane_cut_plane", "plane_cut_fused_again"],
    [
        "plane_cut_fused_unshaded",
        "plane_cut_plane_unshaded",
        "plane_cut_fused_unshaded_again",
    ],
];

/// Тройка `[слитый, плоскость, слитый снова]`: проходы, пара «плоскость → слитый» (≤ 1 разряда, но не ноль), двойник
/// бит в бит, память — известные размеры буферов.
fn assert_triple(summary: &RunSummary, [fused_name, plane_name, again_name]: [&str; 3]) {
    assert_eq!(pass_labels(row(summary, fused_name)), ["isp-end"], "{fused_name}");
    assert_eq!(
        pass_labels(row(summary, plane_name)),
        ["front_pass", "isp-end"],
        "{plane_name}"
    );

    // Пара «плоскость → слитый»: сравнилась, отличие не больше 1 разряда 10 бит (оба без AWB). На ПК у входов стенда нет
    // карты теней, поэтому это ворота только округлений; «по отсчёту против центра ячейки» с настоящей калибровкой меряет
    // isp-vulkan `plane_differs_from_the_fused_pass_only_by_per_sample_shading_on_product_geometry`.
    let (_, plane_note) = digest_of(summary, plane_name);
    println!("  пара {plane_name} → {fused_name}: {plane_note}");
    assert!(
        plane_note.starts_with(&format!("diff_vs={fused_name}:")),
        "{plane_note}"
    );
    assert_eq!(
        number_after(&plane_note, "Δ≥2: "),
        0,
        "отличие больше 1 разряда: {plane_note}"
    );
    // После перевода переднего прохода на поклеточное виньетирование 2×2 (05c, бэклог 23)
    // плоскость сходится со слитым проходом в пределах 1 кода (вплоть до 0 на RADV).
    // Двойник основы: в одном окне бит в бит.
    let (fused_parts, _) = digest_of(summary, fused_name);
    let (again_parts, again_note) = digest_of(summary, again_name);
    assert_eq!(fused_parts, again_parts, "{again_name} обязана совпасть с {fused_name}");
    assert!(again_note.contains(&format!("diff_vs={fused_name}:")), "{again_note}");
    assert_eq!(number_after(&again_note, "Δ≥1: "), 0, "{again_note}");

    // Память — известные размеры: кадр RAW10, плоскость f32, картинка видоискателя (пиксель на ячейку CFA 2×2, то есть
    // 2048×1536; 4 байта у rgb10a2, 8 у fp16).
    let fused = row(summary, fused_name);
    let plane = row(summary, plane_name);
    assert_eq!(memory_part(fused, "raw_frames"), RAW10_VIEWFINDER_FRAME_BYTES);
    assert_eq!(memory_part(plane, "raw_frames"), RAW10_VIEWFINDER_FRAME_BYTES);
    assert_eq!(memory_part(plane, "normalized_plane"), VIEWFINDER_PLANE_BYTES);
    let image = memory_part(fused, "viewfinder_image");
    assert!(
        image == 2048 * 1536 * 4 || image == 2048 * 1536 * 8,
        "картинка {image} байт"
    );
    assert_eq!(memory_part(plane, "viewfinder_image"), image, "та же картинка выхода");
    let plane_memory = plane.extras.gpu_memory.as_ref().unwrap();
    assert_eq!(
        plane_memory.parts().len(),
        3,
        "без стадии нет ни запасных плоскостей, ни памяти стадии"
    );
    assert_eq!(
        plane_memory.total_bytes(),
        RAW10_VIEWFINDER_FRAME_BYTES + VIEWFINDER_PLANE_BYTES + image
    );
}

/// Строки со стадией «эхо» на обоих хозяевах (подставные строки каталога в группе с учётом памяти).
fn staged_entries() -> Vec<&'static CatalogEntry> {
    let template = *find_entry("plane_cut_plane").unwrap();
    let plane: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
        name: "staged_plane_echo",
        kind: WorkloadKind::PlaneViewfinder {
            stage: StageChoice::Candidate { id: ECHO_STAGE },
        },
        ..template
    }));
    let headroom: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
        name: "staged_v4_echo",
        kind: WorkloadKind::HeadroomV4WithStage {
            stage: StageChoice::Candidate { id: ECHO_STAGE },
        },
        ..template
    }));
    vec![plane, headroom]
}

#[test]
fn stage_rows_on_both_hosts_give_the_same_digest_for_windows_of_different_length() {
    let Some(context) = gpu_context_or_skip() else { return };
    let entries = staged_entries();

    let short = run_entries(&context, &entries, 100);
    let long = run_entries(&context, &entries, 600);

    for name in ["staged_plane_echo", "staged_v4_echo"] {
        let (short_row, long_row) = (row(&short, name), row(&long, name));
        assert_eq!(short_row.verdict_word(), "ok", "{name}: {:?}", short_row.violation());
        assert_eq!(long_row.verdict_word(), "ok", "{name}: {:?}", long_row.violation());
        let (short_frames, long_frames) = (measured(short_row).measured_frames, measured(long_row).measured_frames);
        assert_ne!(
            short_frames, long_frames,
            "{name}: окна разной длины дали одно число кадров"
        );
        let (short_parts, short_note) = digest_of(&short, name);
        let (long_parts, _) = digest_of(&long, name);
        println!("{name}: окна {short_frames} и {long_frames} кадров, отпечаток {short_parts:?} ({short_note})");
        assert_eq!(short_parts, long_parts, "{name}: отпечаток зависит от длины окна");
        assert!(
            short_note.contains("digest_after_reset_frames=16"),
            "{name}: {short_note}"
        );
        assert!(
            short_parts.iter().any(|(label, _)| *label == ECHO_MEMORY_PART),
            "{name}: части стадии нет"
        );
        assert!(
            pass_labels(short_row).contains(&"mosaic_stage"),
            "{name}: {:?}",
            pass_labels(short_row)
        );
        assert_eq!(short_row.extras.pipelines_created_during_run, Some(0), "{name}");
    }
    assert_eq!(
        pass_labels(row(&short, "staged_plane_echo")),
        ["front_pass", "mosaic_stage", "isp-end"]
    );
    let v4_labels = pass_labels(row(&short, "staged_v4_echo"));
    assert_eq!(
        &v4_labels[..2],
        ["levels", "mosaic_stage"],
        "стадия V4 — сразу после уровней"
    );
    // Память: серия из 8 кадров RAW10 и плоскость эха (f32 размера кадра) у стадии.
    let plane = row(&short, "staged_plane_echo");
    assert_eq!(memory_part(plane, "raw_frames"), 8 * RAW10_VIEWFINDER_FRAME_BYTES);
    assert_eq!(memory_part(plane, "stage"), VIEWFINDER_PLANE_BYTES);
    let v4 = row(&short, "staged_v4_echo");
    assert_eq!(memory_part(v4, "raw_frames"), 8 * 5120 * 2304);
    assert_eq!(memory_part(v4, "stage"), 4096 * 2304 * 4);
    assert_eq!(
        memory_part(v4, "quality_planes"),
        7 * 4096 * 2304 * 4,
        "семь плоскостей V4"
    );
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}

/// Эталон пары кандидата — та же серия и тот же отпечаток без стадии: с пустой стадией картинка бит в бит та же, а с
/// «эхом» — другая (эталон на одном повторяющемся кадре сравнивал бы разные кадры).
#[test]
fn the_sequence_reference_without_a_stage_matches_an_empty_stage_and_differs_from_the_echo() {
    let Some(context) = gpu_context_or_skip() else { return };
    let template = *find_entry("plane_cut_plane").unwrap();
    let make = |name: &'static str, stage: StageChoice| -> &'static CatalogEntry {
        Box::leak(Box::new(CatalogEntry {
            name,
            kind: WorkloadKind::PlaneViewfinder { stage },
            ..template
        }))
    };
    let entries = [
        make("sequence_reference", StageChoice::NoStageOnSequence),
        make("sequence_passthrough", StageChoice::Candidate { id: PASSTHROUGH_STAGE }),
        make("sequence_echo", StageChoice::Candidate { id: ECHO_STAGE }),
        make("repeated_reference", StageChoice::NoStage),
    ];

    let summary = run_entries(&context, &entries, 100);

    let image = |name: &str| {
        digest_of(&summary, name)
            .0
            .into_iter()
            .find(|(label, _)| *label == "image")
            .unwrap_or_else(|| panic!("{name}: нет части image"))
            .1
    };
    for entry in &entries {
        assert_eq!(row(&summary, entry.name).verdict_word(), "ok", "{}", entry.name);
    }
    assert!(
        digest_of(&summary, "sequence_reference")
            .1
            .contains("digest_after_reset_frames=16")
    );
    assert_eq!(
        image("sequence_passthrough"),
        image("sequence_reference"),
        "пустая стадия меняет картинку"
    );
    assert_ne!(
        image("sequence_echo"),
        image("sequence_reference"),
        "эхо не видно против эталона"
    );
    assert_ne!(
        image("repeated_reference"),
        image("sequence_reference"),
        "серия и один кадр дали одну картинку"
    );
    assert_eq!(
        memory_part(row(&summary, "sequence_reference"), "raw_frames"),
        8 * RAW10_VIEWFINDER_FRAME_BYTES
    );
}

#[test]
fn a_stage_the_factory_does_not_know_fails_the_build_with_its_name() {
    let Some(context) = gpu_context_or_skip() else { return };
    let unknown: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
        name: "staged_unknown",
        kind: WorkloadKind::PlaneViewfinder {
            stage: StageChoice::Candidate {
                id: fasticamera::saturation_bench::bench_stage::BenchStageId("no_such_stage"),
            },
        },
        scene: BenchScene::KindDefault,
        ..*find_entry("plane_cut_plane").unwrap()
    }));
    let summary = run_entries(&context, &[unknown], 100);
    let RowOutcome::Failed { failure } = &summary.rows[0].outcome else {
        panic!("ожидался провал сборки: {:?}", summary.rows[0].outcome);
    };
    assert_eq!(failure.kind, FailureKind::BuildFailed);
    assert!(failure.detail.contains("no_such_stage"), "{}", failure.detail);
}

/// Работа «через плоскость» со стадией «эхо» на малом кадре (быстро и в debug).
fn small_staged_plane(context: &GpuContext) -> PlaneViewfinderSaturation {
    let fused = ViewfinderSaturationConfig {
        frame_size: PixelSize::new(256, 192),
        ..ViewfinderSaturationConfig::default()
    };
    let config = PlaneViewfinderSaturationConfig {
        frames: BenchFrames::Sequence(SequenceConfig::default()),
        digest: DigestRecipe::DEFAULT_TAIL,
        ..PlaneViewfinderSaturationConfig::matching(&fused)
    };
    let extent = ash::vk::Extent2D {
        width: 256,
        height: 192,
    };
    let stage = EchoBenchStage::new(context, extent, config.isp.frame_slots);
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    PlaneViewfinderSaturation::new_synthetic(context, config, params, HostedStage::Stage(Box::new(stage))).unwrap()
}

/// Окно стенда `measure_ms` → отпечаток последнего кадра окна и отпечаток после кадров отпечатка.
fn window_then_replay(context: &GpuContext, measure_ms: u64) -> (WorkloadDigest, WorkloadDigest, u64) {
    let mut work = small_staged_plane(context);
    let mut bench = SaturationBench::new(context, bench_window(measure_ms)).unwrap();
    let report = bench.run(&mut work, &CancelToken::new()).unwrap();
    drop(bench);
    assert!(work.take_failure().is_none());
    context.wait_idle().unwrap();
    let window = work.output_digest().unwrap();
    work.replay_for_digest_blocking().unwrap();
    let replayed = work.output_digest().unwrap();
    (window, replayed, report.total_completed_frames())
}

/// Окна стенда разной длины для проверки механизма (мс).
const CONTROL_WINDOWS_MS: [u64; 5] = [60, 400, 170, 290, 530];

#[test]
fn without_digest_frames_the_window_output_depends_on_its_length_and_with_them_it_does_not() {
    let Some(context) = gpu_context_or_skip() else { return };
    let runs: Vec<(WorkloadDigest, WorkloadDigest, u64)> = CONTROL_WINDOWS_MS
        .iter()
        .map(|measure_ms| window_then_replay(&context, *measure_ms))
        .collect();
    // Без кадров отпечатка: последний кадр окна — тот кадр серии, на котором окно кончилось. После долгого окна память
    // эха входит в цикл длиной в серию (8 кадров), поэтому два окна могут случайно кончиться на одном кадре круга; из
    // пяти окон хотя бы два обязаны дать разный выход (вероятность совпадения всех — (1/8)⁴).
    let window_digests: std::collections::HashSet<_> =
        runs.iter().map(|(window, _, _)| window.parts()[0].digest).collect();
    let frames: Vec<u64> = runs.iter().map(|(_, _, frames)| *frames).collect();
    assert!(
        window_digests.len() > 1,
        "выход окна одинаков при {frames:?} кадрах: проверка детерминизма была бы пустой"
    );
    // С кадрами отпечатка: один и тот же при любой длине окна.
    for (_, replayed, frames) in &runs[1..] {
        assert_eq!(replayed, &runs[0].1, "отпечаток после {frames} кадров окна");
    }
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}
