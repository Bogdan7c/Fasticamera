//! Кандидаты временного слоя шумодава на стенде насыщения (план `denoise`, сессия 05, пакет G2) на настоящем GPU ПК
//! (RADV, полная validation).
//!
//! Что проверяется (результат, а не вызов):
//! * строка-кандидат на каждом хозяине (видоискатель через плоскость 4096×3072 — кандидат 1, V4 4096×2304 — кандидат 2)
//!   и эталон «серия без стадии» меряются исполнителем телефона (`TemporalStageFactory`): цифра и вердикт `ok`, ни
//!   одного пайплайна за прогон, проход `mosaic_stage`; паритет стадии на устройстве измерен на кадре 1024×768 /
//!   1024×576, сложено 15 из 16, сверх допуска и не-чисел — ноль;
//! * отпечаток (картинка/выход и память слоя) ОДИН И ТОТ ЖЕ при окнах разной длины; кандидат меняет выход эталона;
//! * память строки = отчёт слоя (две пары «значения + карта», uniform-блоки слотов) плюс буферы хозяина;
//! * паритет не пустой: эталон CPU с другими ручками проваливается на тех же кадрах;
//! * факты серии доходят до слоя по смыслу: после K кадров карта накопления на большей части кадра далеко выше 1
//!   (неверный знак сдвига или масштаб шума оставили бы её около 1).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod saturation_stage_support;

use camera_contract::geometry::PixelSize;
use denoise_model::{FoldStrength, NoiseCheckParams, SaturationLevel, TemporalParams, TemporalVariant};
use denoise_vulkan::layout::decode_counts;
use denoise_vulkan::{ANCHORED_FRAME_UNIFORM_BYTES, FRAME_UNIFORM_BYTES, HistoryPrecision};
use fasticamera::saturation_bench::bench_stage::{BenchStageError, BenchStageFactory, BenchStageId, BenchStageSetup};
use fasticamera::saturation_bench::catalog::{CatalogEntry, find_entry};
use fasticamera::saturation_bench::digest_report::DigestOutcome;
use fasticamera::saturation_bench::inputs::PipelineKind;
use fasticamera::saturation_bench::report::{RowOutcome, RunSummary, WorkloadRow};
use fasticamera::saturation_bench::stage_parity::{StageParityOutcome, StageParityRecord, StageParityRequest};
use fasticamera::saturation_bench::temporal_stage::TemporalStageFactory;
use fasticamera::saturation_bench::temporal_stage::adapter::DenoiserBenchStage;
use fasticamera::saturation_bench::temporal_stage::device_parity::{CpuReference, measure, measure_against};
use fasticamera::saturation_bench::temporal_stage::recipe::resolve;
use gpu_vulkan::context::GpuContext;
use isp_model::lens_shading::{LensShadingGainMap, LensShadingStep};
use isp_vulkan::quality::MosaicStage;
use isp_vulkan::saturation::{
    BenchMosaicStage, DEFAULT_DIGEST_FRAMES, STAGE_PROBE_FRAME_SLOTS, SequenceConfig, SequenceScene, StageParityProbe,
    StageParityProbeConfig,
};
use saturation_stage_support::{gpu_context_or_skip, product_inputs, row, run_entries_with};

/// Слотов кадра у стенда тестов (`bench_window`).
const BENCH_SLOTS: u64 = 2;

/// Фабрика кандидатов без паритета на устройстве: второй прогон теста «окна разной длины» паритет не повторяет.
struct WithoutDeviceParity;

impl BenchStageFactory for WithoutDeviceParity {
    fn create(
        &self,
        id: BenchStageId,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Box<dyn BenchMosaicStage>, BenchStageError> {
        TemporalStageFactory.create(id, setup)
    }
}

fn entries(names: &[&str]) -> Vec<&'static CatalogEntry> {
    names.iter().map(|name| find_entry(name).unwrap()).collect()
}

fn digest_parts(summary: &RunSummary, name: &str) -> Vec<(&'static str, String)> {
    match row(summary, name).digest.as_ref().expect("дайджест") {
        DigestOutcome::Computed { parts, .. } => parts.iter().map(|part| (part.label, part.digest.clone())).collect(),
        DigestOutcome::Unavailable { reason } => panic!("{name}: дайджест недоступен: {reason}"),
    }
}

fn memory_part(row: &WorkloadRow, label: &str) -> u64 {
    row.extras
        .gpu_memory
        .as_ref()
        .expect("память учтена")
        .part(label)
        .unwrap_or_else(|| {
            panic!("{}: нет доли памяти {label}", row.name);
        })
}

/// Байт памяти слоя: две пары «значения + карта накопления» и uniform-блок на слот.
fn denoiser_bytes(width: u64, height: u64, precision: HistoryPrecision) -> u64 {
    let samples = width * height;
    2 * (samples * precision.value_bytes_per_sample() + samples * 2) + BENCH_SLOTS * FRAME_UNIFORM_BYTES
}

fn passed_parity(row: &WorkloadRow) -> &StageParityRecord {
    match row.extras.stage_parity.as_ref() {
        Some(StageParityOutcome::Measured(record)) if record.passed() => {
            // Пакет I: что из трудных случаев видела сверка на кадре паритета строки.
            println!(
                "{}: покрытие паритета {:?}, пробелы {:?}",
                row.name,
                record.coverage,
                record.coverage.gaps()
            );
            record
        }
        other => panic!("{}: паритет стадии не прошёл: {other:?}", row.name),
    }
}

#[test]
fn candidate_rows_on_both_hosts_measure_pass_device_parity_and_keep_their_digest_across_windows() {
    let Some(context) = gpu_context_or_skip() else { return };
    let names = [
        "tvf_ref",
        "tvf_nc16b",
        "tvf_ref2",
        "tvid_ref",
        "tvid_nc16c",
        "tvid_ref2",
    ];
    let short = run_entries_with(&context, &entries(&names), 100, Box::new(TemporalStageFactory));
    let long = run_entries_with(&context, &entries(&names), 500, Box::new(WithoutDeviceParity));

    for name in names {
        let (short_row, long_row) = (row(&short, name), row(&long, name));
        assert_eq!(short_row.verdict_word(), "ok", "{name}: {:?}", short_row.violation());
        assert_eq!(long_row.verdict_word(), "ok", "{name}: {:?}", long_row.violation());
        assert_eq!(short_row.extras.pipelines_created_during_run, Some(0), "{name}");
        let short_frames = match &short_row.outcome {
            RowOutcome::Measured { measurement } => measurement.measured_frames,
            other => panic!("{name}: {other:?}"),
        };
        let long_frames = match &long_row.outcome {
            RowOutcome::Measured { measurement } => measurement.measured_frames,
            other => panic!("{name}: {other:?}"),
        };
        assert_ne!(short_frames, long_frames, "{name}: окна одной длины");
        assert_eq!(
            digest_parts(&short, name),
            digest_parts(&long, name),
            "{name}: отпечаток зависит от длины окна"
        );
    }
    // Эталоны паритета не имеют (стадии нет), кандидаты — имеют и проходят на кадре паритета.
    assert_eq!(row(&short, "tvf_ref").extras.stage_parity, None);
    let viewfinder_parity = passed_parity(row(&short, "tvf_nc16b"));
    let video_parity = passed_parity(row(&short, "tvid_nc16c"));
    for record in [viewfinder_parity, video_parity] {
        assert_eq!(
            (record.frames, record.folded_frames),
            (DEFAULT_DIGEST_FRAMES, DEFAULT_DIGEST_FRAMES - 1)
        );
        println!("паритет стадии: {record:?}");
    }
    assert_eq!((viewfinder_parity.width, viewfinder_parity.height), (1024, 768));
    assert_eq!((video_parity.width, video_parity.height), (1024, 576));

    // Двойники эталонов в одном окне — бит в бит: видоискатель по паре (картинка), V4 — по частям отпечатка.
    assert_eq!(digest_parts(&short, "tvf_ref"), digest_parts(&short, "tvf_ref2"));
    assert_eq!(digest_parts(&short, "tvid_ref"), digest_parts(&short, "tvid_ref2"));
    let twin_note = match row(&short, "tvf_ref2").digest.as_ref().expect("дайджест") {
        DigestOutcome::Computed { frame_note, .. } => frame_note.clone().unwrap_or_default(),
        DigestOutcome::Unavailable { reason } => panic!("{reason}"),
    };
    assert!(
        twin_note.contains("diff_vs=tvf_ref:") && twin_note.contains("Δ≥1: 0"),
        "{twin_note}"
    );

    // Отпечаток кандидата: картинка не та, что у эталона (слой работает), и в нём память слоя.
    let reference = digest_parts(&short, "tvf_ref");
    let candidate = digest_parts(&short, "tvf_nc16b");
    let image = |parts: &[(&'static str, String)]| {
        parts
            .iter()
            .find(|(label, _)| *label == "image")
            .map(|(_, hex)| hex.clone())
    };
    assert_ne!(image(&reference), image(&candidate), "кандидат не изменил картинку");
    for label in ["history_values", "history_counts"] {
        assert!(
            candidate.iter().any(|(part, _)| *part == label),
            "{label}: {candidate:?}"
        );
    }

    // Память: слой — его отчёт; хозяин — прежние доли (кандидату 2 нужны запасные плоскости «чтения соседей»).
    let plane = row(&short, "tvf_nc16b");
    assert_eq!(
        memory_part(plane, "stage"),
        denoiser_bytes(4096, 3072, HistoryPrecision::F16)
    );
    let reserved = plane.extras.gpu_memory.as_ref().unwrap().part("neighbour_planes");
    assert_eq!(
        reserved.unwrap_or(0),
        0,
        "кандидат 1 — «на месте»: запасные плоскости не нужны"
    );
    assert_eq!(memory_part(plane, "normalized_plane"), 4096 * 3072 * 4);
    assert_eq!(memory_part(plane, "raw_frames"), 8 * 5120 * 3072);
    let video = row(&short, "tvid_nc16c");
    assert_eq!(
        memory_part(video, "stage"),
        denoiser_bytes(4096, 2304, HistoryPrecision::F16)
    );
    let reference_memory = row(&short, "tvid_ref").extras.gpu_memory.as_ref().unwrap();
    assert_eq!(reference_memory.part("stage").unwrap_or(0), 0, "у эталона стадии нет");
    assert_eq!(
        video.extras.gpu_memory.as_ref().unwrap().total_bytes(),
        reference_memory.total_bytes() + denoiser_bytes(4096, 2304, HistoryPrecision::F16),
        "кандидат V4 = эталон + слой: хозяину стадия ничего лишнего не стоит"
    );
    for candidate_row in [plane, video] {
        let memory = candidate_row.extras.gpu_memory.as_ref().unwrap();
        let sum: u64 = memory.parts().iter().map(|part| part.bytes).sum();
        assert_eq!(memory.total_bytes(), sum, "{}", candidate_row.name);
    }
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}

/// Запрос паритета на малом кадре (тест быстрый; телефон мерит на 1024×768).
fn small_request<'a>(context: &'a GpuContext, params: &'a isp_model::params::IspParams) -> StageParityRequest<'a> {
    StageParityRequest {
        context,
        params,
        frame_size: PixelSize::new(256, 192),
        sequence: SequenceConfig::default(),
        frames: 8,
    }
}

/// Крутая неоднородная карта 7×5 (как `denoise-vulkan/tests/support/lens_map.rs`): у каналов разный размах, до ≈ 3.
fn steep_map() -> std::sync::Arc<LensShadingGainMap> {
    let (columns, rows) = (7_u32, 5_u32);
    let points = (0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| {
                let horizontal = column as f32 / (columns - 1) as f32;
                let vertical = row as f32 / (rows - 1) as f32;
                let mut gains = [1.0_f32; 4];
                for (channel, gain) in gains.iter_mut().enumerate() {
                    let strength = 0.6 + 0.4 * channel as f32;
                    *gain = 1.0 + strength * (horizontal * horizontal + 0.5 * vertical + 0.3 * horizontal * vertical);
                }
                gains
            })
        })
        .collect();
    std::sync::Arc::new(LensShadingGainMap::new(columns, rows, points).unwrap())
}

#[test]
fn device_parity_passes_with_the_recipe_and_fails_when_the_cpu_reference_has_other_knobs() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let request = small_request(&context, &params);
    for id in ["nc16c", "nc32b"] {
        let recipe = resolve(BenchStageId(id)).unwrap();
        match measure(&recipe, &request) {
            StageParityOutcome::Measured(record) => {
                assert!(record.passed(), "{id}: {record:?}");
                assert_eq!(record.folded_frames, 7, "{id}");
                // Пакет I: что из трудных случаев видела сверка на сцене строки.
                println!(
                    "{id}: покрытие паритета {:?}, пробелы {:?}",
                    record.coverage,
                    record.coverage.gaps()
                );
            }
            other => panic!("{id}: {other:?}"),
        }
    }
    // С настоящей неоднородной картой виньетирования (на телефоне она есть всегда): усиление и обрезка свои в каждой
    // точке — упаковщик карты GPU и факты смысла плоскости на CPU обязаны сойтись и на кадре паритета.
    let mut shaded = params.clone();
    shaded.lens_shading = LensShadingStep::Apply(steep_map());
    let shaded_request = small_request(&context, &shaded);
    for id in ["nc16b", "nc16c"] {
        match measure(&resolve(BenchStageId(id)).unwrap(), &shaded_request) {
            StageParityOutcome::Measured(record) => assert!(record.passed(), "{id} с картой: {record:?}"),
            other => panic!("{id} с картой: {other:?}"),
        }
    }
    // Тот же слой, эталон с силой сложения 0,5 вместо умолчания: обязан разойтись (иначе сверка ничего не сверяет).
    let recipe = resolve(BenchStageId("nc16b")).unwrap();
    let weaker = CpuReference {
        variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams {
            strength: FoldStrength::new(0.5).unwrap(),
            ..NoiseCheckParams::default()
        }),
        params: recipe.params().unwrap(),
    };
    match measure_against(&recipe, &weaker, &request) {
        StageParityOutcome::Measured(record) => {
            assert!(!record.passed(), "{record:?}");
            assert!(
                record.over_tolerance > 1000,
                "расхождение должно быть массовым: {record:?}"
            );
            assert!(record.first_violation.is_some());
        }
        other => panic!("{other:?}"),
    }
}

/// Пакет J: паритет сверяет и ПАМЯТЬ, которую слой записал, а не только выход. Один кадр — начало памяти: выход =
/// вход у обеих сторон, а эталон с порогом насыщения 0,5 вместо 0,99 пишет другие метки насыщения. Сверка одного
/// выхода такое расхождение не видит (память GPU уходит эталону следующего кадра), сверка памяти — обязана.
#[test]
fn device_parity_fails_when_only_the_written_memory_differs_from_the_reference() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let request = StageParityRequest {
        frames: 1,
        ..small_request(&context, &params)
    };
    for id in ["nc16b", "nc32b"] {
        let recipe = resolve(BenchStageId(id)).unwrap();
        let other_marks = CpuReference {
            variant: recipe.variant(),
            params: TemporalParams {
                saturation: SaturationLevel::new(0.5).unwrap(),
                ..recipe.params().unwrap()
            },
        };
        match measure_against(&recipe, &other_marks, &request) {
            StageParityOutcome::Measured(record) => {
                assert_eq!(record.over_tolerance, 0, "{id}: выход начала памяти = вход: {record:?}");
                assert!(
                    !record.passed(),
                    "{id}: метки памяти разошлись, а паритет зелёный: {record:?}"
                );
            }
            other => panic!("{id}: {other:?}"),
        }
        // С эталоном рецепта тот же один кадр проходит: сверка памяти не ложно-красная.
        match measure(&recipe, &request) {
            StageParityOutcome::Measured(record) => assert!(record.passed(), "{id}: {record:?}"),
            other => panic!("{id}: {other:?}"),
        }
    }
}

/// Пакет J: строка-кандидат, чей рецепт с эталоном не сверяется (каталог и рецепт разошлись), — «не измерено»
/// с причиной, а не тихое «паритета нет» (иначе сводка пишет `unavailable`, а вердикт строки остаётся `ok`).
#[test]
fn device_parity_of_a_recipe_that_does_not_compare_is_unavailable_not_silent() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let request = small_request(&context, &params);
    for id in ["nc_rs", "nc_id", "nc_k"] {
        match TemporalStageFactory.device_parity(BenchStageId(id), &request) {
            Some(StageParityOutcome::Unavailable { reason }) => assert!(reason.contains(id), "{id}: {reason}"),
            other => panic!("{id}: {other:?}"),
        }
    }
}

#[test]
fn sequence_facts_make_the_denoiser_accumulate_over_most_of_the_frame() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let size = PixelSize::new(256, 192);
    let extent = ash::vk::Extent2D {
        width: size.width,
        height: size.height,
    };
    // Круг радиуса 3 px (шаг ≈ 2,3 px между кадрами): перенос с неверным знаком или без переноса промахивается на
    // 2–5 px — по шашечкам и фактуре сцены память отбрасывается почти везде.
    let moving_sequence = SequenceConfig {
        path_radius_px: 3.0,
        ..SequenceConfig::default()
    };
    for id in ["nc16b", "nc16n"] {
        let recipe = resolve(BenchStageId(id)).unwrap();
        let setup = BenchStageSetup {
            context: &context,
            extent,
            frame_slots: STAGE_PROBE_FRAME_SLOTS,
        };
        let mut stage = DenoiserBenchStage::new(&setup, recipe).unwrap();
        let mut probe = StageParityProbe::new(
            &context,
            StageParityProbeConfig {
                frame_size: size,
                sequence: moving_sequence,
                raw10_row_padding_bytes: 0,
            },
            params.clone(),
            stage.access(),
        )
        .unwrap();
        stage.reset_for_digest();
        for frame in 0..u64::from(DEFAULT_DIGEST_FRAMES) {
            probe.run_frame_blocking(frame, &mut stage).unwrap();
        }
        let history = stage.denoiser().latest_history().unwrap();
        let mut counts: Vec<f32> = decode_counts(&history.counts.read_back_blocking().unwrap())
            .iter()
            .map(|count| count.frames)
            .collect();
        counts.sort_by(f32::total_cmp);
        let median = counts[counts.len() / 2];
        let lower_quartile = counts[counts.len() / 4];
        println!("{id}: карта накопления: четверть {lower_quartile}, медиана {median}");
        // Замер ПК (RADV): верный перенос — медиана 7, четверть 2; перенос с неверным знаком — медиана 3, четверть 1.
        // Порог посередине: проверка различает «факты верны» и «сдвиг перевёрнут» (и «шум занижен» — там медиана ≈ 1).
        assert!(
            median >= 6.0 && lower_quartile >= 2.0,
            "{id}: четверть {lower_quartile}, медиана {median}"
        );
    }
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}

/// Цена групп на ПК (не ворота — те только на телефоне): мс/кадр, память и время паритета каждой строки. Запуск вручную:
/// `cargo test -p fasticamera-app --release --test saturation_temporal -- --ignored --nocapture`.
#[test]
#[ignore = "замер на ПК вручную"]
fn pc_cost_of_both_groups() {
    let Some(context) = gpu_context_or_skip() else { return };
    let groups: Vec<String> = match std::env::var("FASTICAMERA_PC_GROUPS") {
        // Список групп через запятую (например, `temporal_ablation`); без переменной — обе группы кандидатов.
        Ok(list) => list.split(',').map(str::to_owned).collect(),
        Err(_) => vec!["temporal_vf".to_owned(), "temporal_video".to_owned()],
    };
    for group in &groups {
        let rows = fasticamera::saturation_bench::catalog::expand_name(group).unwrap();
        let started = std::time::Instant::now();
        let summary = run_entries_with(&context, &rows, 1000, Box::new(TemporalStageFactory));
        println!("{group}: прогон {:.1} с", started.elapsed().as_secs_f64());
        for row in &summary.rows {
            let cost = match &row.outcome {
                RowOutcome::Measured { measurement } => measurement.frame_cost_ms.unwrap_or(f64::NAN),
                _ => f64::NAN,
            };
            let mib = row
                .extras
                .gpu_memory
                .as_ref()
                .map_or(f64::NAN, |memory| memory.total_bytes() as f64 / 1048576.0);
            let parity = row
                .extras
                .stage_parity
                .as_ref()
                .map(|outcome| outcome.compact_row(row.name))
                .unwrap_or_default();
            println!(
                "  {:<11} {cost:7.3} мс/кадр {mib:7.1} МиБ {} {parity}",
                row.name,
                row.verdict_word()
            );
        }
    }
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    for id in ["nc16c", "nc32b"] {
        let request = StageParityRequest {
            frame_size: PixelSize::new(1024, 768),
            frames: DEFAULT_DIGEST_FRAMES,
            ..small_request(&context, &params)
        };
        let started = std::time::Instant::now();
        let outcome = measure(&resolve(BenchStageId(id)).unwrap(), &request);
        println!(
            "паритет {id} 1024×768 × 16: {:.2} с, {}",
            started.elapsed().as_secs_f64(),
            outcome.compact_row(id)
        );
    }
}

/// Пакет I: паритет на ПРОБНИКЕ (группа `temporal_probe`) у каждого рецепта проходит и видит ВСЕ трудные случаи —
/// пересветы, нули входа и памяти, денормали `f16` в памяти, насыщенные метки, накопление больше одного кадра. Кадр и
/// серия — как у строки группы (1024×768, пробник, 16 кадров). На «натуре» строк `temporal_vf` денормалей памяти 0–3
/// на 16 кадров (у билинейной — ни одного), поэтому без этой группы устройство их не проверяло.
#[test]
fn probe_scene_parity_of_every_recipe_passes_and_covers_every_hard_case() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let request = StageParityRequest {
        context: &context,
        params: &params,
        frame_size: PixelSize::new(1024, 768),
        sequence: SequenceConfig {
            scene: SequenceScene::Probe,
            ..SequenceConfig::default()
        },
        frames: DEFAULT_DIGEST_FRAMES,
    };
    for entry in fasticamera::saturation_bench::catalog::group_entries(
        fasticamera::saturation_bench::catalog::WorkloadGroup::TemporalProbe,
    ) {
        let id = match entry.kind {
            fasticamera::saturation_bench::catalog::WorkloadKind::PlaneViewfinder {
                stage: fasticamera::saturation_bench::bench_stage::StageChoice::Candidate { id },
            } => id,
            other => panic!("{}: {other:?}", entry.name),
        };
        match measure(&resolve(id).unwrap(), &request) {
            StageParityOutcome::Measured(record) => {
                println!("{}: {:?}", entry.name, record.coverage);
                assert!(record.passed(), "{}: {record:?}", entry.name);
                assert_eq!(
                    record.coverage.gaps(),
                    Vec::<&str>::new(),
                    "{}: {:?}",
                    entry.name,
                    record.coverage
                );
                assert_eq!(record.coverage.max_count, DEFAULT_DIGEST_FRAMES, "{}", entry.name);
            }
            other => panic!("{}: {other:?}", entry.name),
        }
    }
}

/// Быстрый пошаговый паритет опорной памяти по всем трём выборкам (`anc_n`, `anc_b`, `anc_c`) и с крутой
/// картой виньетирования на малом кадре (256×192 × 8): проверяет формулу, память, флаги и отказ на чужих ручках.
#[test]
fn anchored_device_parity_passes_for_all_samplers_and_catches_wrong_knobs() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let request = small_request(&context, &params);
    for id in ["anc_n", "anc_b", "anc_c"] {
        let recipe = resolve(BenchStageId(id)).unwrap();
        let outcome = measure(&recipe, &request);
        println!("{id} (без карты): {outcome:?}");
        match outcome {
            StageParityOutcome::Measured(record) => {
                assert!(record.passed(), "{id}: {record:?}");
                assert_eq!(record.folded_frames, 7, "{id}");
            }
            other => panic!("{id}: {other:?}"),
        }
    }
    let mut shaded = params.clone();
    shaded.lens_shading = LensShadingStep::Apply(steep_map());
    let shaded_request = small_request(&context, &shaded);
    for id in ["anc_b", "anc_c"] {
        let outcome = measure(&resolve(BenchStageId(id)).unwrap(), &shaded_request);
        println!("{id} (с картой): {outcome:?}");
        match outcome {
            StageParityOutcome::Measured(record) => assert!(record.passed(), "{id} с картой: {record:?}"),
            other => panic!("{id} с картой: {other:?}"),
        }
    }
    // Самопроверка паритета: эталон с другой силой сложения обязан провалиться!
    let recipe = resolve(BenchStageId("anc_c")).unwrap();
    let weaker = CpuReference {
        variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams {
            strength: FoldStrength::new(0.25).unwrap(),
            ..NoiseCheckParams::default()
        }),
        params: recipe.params().unwrap(),
    };
    match measure_against(&recipe, &weaker, &request) {
        StageParityOutcome::Measured(record) => {
            assert!(!record.passed(), "подмена ручек обязана ломать паритет: {record:?}");
            assert!(record.memory.counts > 0 || record.over_tolerance > 0, "{record:?}");
        }
        other => panic!("{other:?}"),
    }
}

/// Сессия 05c: опорная память (`MemoryForm::Anchored`: `RGBA16F` + `R8_UINT`, 3 пары образов) на обоих
/// хозяевах (`temporal_anchored_vf`, `temporal_anchored_video`): замер, точный учёт памяти GPU,
/// стабильный отпечаток, зелёный пошаговый паритет на устройстве и красный при подмене ручек эталона,
/// плюс чистый прогон абляций `anc_np` и `anc_u` без ошибок validation.
#[test]
fn anchored_workloads_measure_pass_device_parity_and_catch_wrong_knobs() {
    let Some(context) = gpu_context_or_skip() else { return };
    let names = [
        "tav_ref",
        "tav_anc_n",
        "tav_anc_b",
        "tav_anc_c",
        "tav_anc_np",
        "tav_anc_u",
        "tav_ref2",
        "tad_ref",
        "tad_anc_c",
        "tad_anc_u",
        "tad_ref2",
    ];
    let summary = run_entries_with(&context, &entries(&names), 100, Box::new(TemporalStageFactory));
    for name in names {
        let r = row(&summary, name);
        assert_eq!(r.verdict_word(), "ok", "{name}: {:?}", r.violation());
        assert_eq!(r.extras.pipelines_created_during_run, Some(0), "{name}");
    }
    // Паритет на устройстве прошёл у всех кандидатов опорной памяти и не пуст.
    for name in ["tav_anc_n", "tav_anc_b", "tav_anc_c", "tad_anc_c"] {
        let record = passed_parity(row(&summary, name));
        assert_eq!(
            (record.frames, record.folded_frames),
            (DEFAULT_DIGEST_FRAMES, DEFAULT_DIGEST_FRAMES - 1),
            "{name}"
        );
    }
    // У абляций `CostOnly` паритета нет (они меняют ответ).
    assert_eq!(row(&summary, "tav_anc_np").extras.stage_parity, None);
    assert_eq!(row(&summary, "tav_anc_u").extras.stage_parity, None);
    // Учёт памяти GPU опорной памяти: 3 × (W/2 × H/2) × (8 + 1) + frame_counts (W/2 × H/2) + 2 × ANCHORED_FRAME_UNIFORM_BYTES.
    let expected_vf = (4096 / 2) * (3072 / 2) * (3 * 9 + 1) + BENCH_SLOTS * ANCHORED_FRAME_UNIFORM_BYTES;
    let expected_vid = (4096 / 2) * (2304 / 2) * (3 * 9 + 1) + BENCH_SLOTS * ANCHORED_FRAME_UNIFORM_BYTES;
    assert_eq!(memory_part(row(&summary, "tav_anc_c"), "stage"), expected_vf);
    assert_eq!(memory_part(row(&summary, "tad_anc_c"), "stage"), expected_vid);
    // Двойники эталонов совпали бит-в-бит.
    assert_eq!(digest_parts(&summary, "tav_ref"), digest_parts(&summary, "tav_ref2"));
    assert_eq!(digest_parts(&summary, "tad_ref"), digest_parts(&summary, "tad_ref2"));

    // Самопроверка паритета: эталон с другой силой сложения обязан провалиться!
    let params = product_inputs().params(PipelineKind::Viewfinder).unwrap();
    let request = small_request(&context, &params);
    let recipe = resolve(BenchStageId("anc_c")).unwrap();
    let weaker = CpuReference {
        variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams {
            strength: FoldStrength::new(0.25).unwrap(),
            ..NoiseCheckParams::default()
        }),
        params: recipe.params().unwrap(),
    };
    match measure_against(&recipe, &weaker, &request) {
        StageParityOutcome::Measured(record) => {
            assert!(!record.passed(), "подмена ручек обязана ломать паритет: {record:?}");
            assert!(record.memory.counts > 0 || record.over_tolerance > 0, "{record:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}
