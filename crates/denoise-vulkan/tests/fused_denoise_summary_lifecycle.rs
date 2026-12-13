//! Жизнь сводок стадий шумодава (flight-recorder 04, слой `denoise`) на реальном GPU (RADV, validation): близнецы не
//! меняют картинку, строятся только по запросу, не оставляют чужих чисел и честно говорят «стадия не работала».
//!
//! Что доказываем (результат, а не вызов):
//! 1. **Картинка та же.** Последовательность с рестартом, мягкой перевязкой, откатом на GPU, переносом памяти между
//!    сетками и повторным рестартом даёт побитово ту же очищенную мозаику с близнецами и без них — во всех четырёх
//!    пространственных режимах и при сетках зон от 1×1 до 32×32.
//! 2. **Режим считает шейдер.** Режим кадра, который пропатчил GPU уже после записи CPU, попадает в `restart_cells` обеих
//!    стадий; мягкая перевязка и перенос между сетками — в `rebase_cells`.
//! 3. **Пайплайны.** Близнецы не строятся, пока их не попросили; запрос строит ровно нужные (7 у продукта, 11 у
//!    стенда); кадры без сводок и смена сетки пайплайнов не добавляют; пересозданный шумодав начинает без близнецов.
//! 4. **Судьба сводки слота и отказы.** Стадия, которой на кадре не было, — `NotRun`, а не нули; кадр без сводки и откат
//!    отправки не оставляют чужих чисел; запрос без близнецов — отказ ДО того, как шумодав забрал факты кадра.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop, ZoomFactor};
use denoise_model::params::HistorySampler;
use denoise_model::{FusedSpatialMode, TemporalParams};
use denoise_vulkan::{
    DenoiseStageCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest, DenoiseSummaryStage, FusedOutcome,
    FusedPipelineProfile,
};
use gpu_vulkan::live_objects::LiveObjectKind;
use isp_vulkan::quality::QualityError;
use support::summary_rig::{RigConfig, SummaryRig, ZoneTable, collect, noisy_frame, patch_frame_mode};

const SENSOR: (u32, u32) = (128, 96);

/// Пикселей, на которых сидят выбросы (горячие) — чтобы активировался и `denoise_hot`.
const HOT_PIXELS: [(u32, u32); 3] = [(30, 20), (90, 60), (50, 41)];

fn scene_frame(rig: &SummaryRig, frame: u32) -> Vec<u16> {
    let params = rig.params().clone();
    let left = 8 + 5 * i64::from(frame % 8);
    noisy_frame(SENSOR, &params, 3000 + u64::from(frame), |x, y| {
        if HOT_PIXELS.contains(&(x, y)) {
            return 0.9;
        }
        let (px, py) = (i64::from(x), i64::from(y));
        if px >= left && px < left + 36 && (30..54).contains(&py) {
            0.55 - 0.0015 * ((px * 7 + py * 13) % 61) as f32
        } else {
            0.18 + 0.0004 * x as f32 + 0.0003 * y as f32
        }
    })
}

fn pipelines(context: &gpu_vulkan::context::GpuContext) -> usize {
    context.live_objects().count(LiveObjectKind::Pipeline)
}

/// Событие последовательности кадров стенда.
#[derive(Clone, Copy)]
enum Event {
    None,
    SoftRebase,
    GpuResetsToRestart,
    ZoomIn,
    ZoomOut,
    MemoryReset,
}

/// Последовательность: 0 — первый кадр (рестарт), 3 — мягкая перевязка, 5 — откат на GPU, 7 — вход в зум с переносом
/// памяти, 9 — выход из зума, 11 — сброс памяти (рестарт). Остальные — обычное сложение.
const SEQUENCE: [Event; 13] = [
    Event::None,
    Event::None,
    Event::None,
    Event::SoftRebase,
    Event::None,
    Event::GpuResetsToRestart,
    Event::None,
    Event::ZoomIn,
    Event::None,
    Event::ZoomOut,
    Event::None,
    Event::MemoryReset,
    Event::None,
];

/// Что случилось на кадре, по версии самого шумодава.
#[derive(Debug, Clone, PartialEq)]
struct FrameFacts {
    mosaic_bits: Vec<u32>,
    restarted: bool,
    soft_rebase: bool,
    grid_carry: bool,
}

/// Гоняет последовательность; `requests` выбирает запрос сводок кадра. Для каждого кадра возвращает факты и мозаику.
fn run_sequence(
    context: &gpu_vulkan::context::GpuContext,
    mode: FusedSpatialMode,
    stand: Option<HistorySampler>,
    request_for: impl Fn(usize) -> DenoiseSummaryRequest,
    mut on_frame: impl FnMut(usize, Event, &SummaryRig, &support::summary_rig::Step),
) -> Vec<FrameFacts> {
    let mut config = RigConfig::product(SENSOR);
    config.spatial_mode = mode;
    if stand.is_some() {
        config.profile = FusedPipelineProfile::All;
    }
    let mut rig = SummaryRig::new(context, config);
    // Откат решателя эмулируется командой передачи по блоку кадра: тестовый шов даёт блокам `TRANSFER_DST`.
    rig.gpu.make_frame_blocks_gpu_updatable_for_tests().unwrap();
    if let Some(sampler) = stand {
        rig.gpu.set_temporal_params(TemporalParams {
            sampler,
            ..support::summary_rig::product_preset().temporal_params
        });
    }
    if request_for(0) != DenoiseSummaryRequest::Off {
        rig.gpu.ensure_denoise_summaries().unwrap();
    }
    rig.carry_history_on_grid_change(4.0);
    let zoom = ViewfinderCrop::centered(CropAspect::SensorNative, ZoomFactor::new(1.25).unwrap());
    let mut facts = Vec::new();
    for (index, event) in SEQUENCE.iter().copied().enumerate() {
        match event {
            Event::SoftRebase => rig.gpu.request_soft_rebase(),
            Event::ZoomIn => rig.set_crop(&zoom),
            Event::ZoomOut => rig.set_crop(&ViewfinderCrop::FULL_SENSOR),
            Event::MemoryReset => rig.reset_memory(),
            Event::None | Event::GpuResetsToRestart => {}
        }
        let codes = scene_frame(&rig, index as u32);
        let request = request_for(index);
        let step = if matches!(event, Event::GpuResetsToRestart) {
            rig.step_with_hook(&codes, request, &mut patch_frame_mode(context, 1))
        } else {
            rig.step(&codes, request)
        };
        on_frame(index, event, &rig, &step);
        facts.push(FrameFacts {
            mosaic_bits: step.mosaic_bits.clone(),
            restarted: matches!(step.outcome, FusedOutcome::Restarted { .. }),
            soft_rebase: rig.gpu.last_was_soft_rebase(),
            grid_carry: rig.gpu.last_was_grid_carry(),
        });
    }
    facts
}

#[test]
fn twins_leave_the_cleaned_picture_bit_identical_through_restart_rebase_gpu_reset_grid_carry_and_reset() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    // Сетки зон по кадрам: от одной зоны до предела 32×32 и обратно (картинка от сетки не зависит).
    let grids = [(4, 4), (1, 1), (8, 6), (32, 32), (16, 16), (2, 3), (4, 4)];
    for mode in [
        FusedSpatialMode::Off,
        FusedSpatialMode::Bilateral5x5,
        FusedSpatialMode::Bilateral3x3,
        FusedSpatialMode::ChromaOnlyHalfRes,
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
    ] {
        let plain = run_sequence(&context, mode, None, |_| DenoiseSummaryRequest::Off, |_, _, _, _| {});
        let mut ran_stages = Vec::new();
        let twin = run_sequence(
            &context,
            mode,
            None,
            |index| {
                let (columns, rows) = grids[index % grids.len()];
                collect(columns, rows)
            },
            |index, event, rig, step| {
                let summaries = step.summaries.expect("запрошены сводки");
                ran_stages.push((
                    index,
                    summaries.hot != DenoiseStageCollect::NotRun,
                    summaries.temporal != DenoiseStageCollect::NotRun,
                    summaries.spatial != DenoiseStageCollect::NotRun,
                ));
                let cells = u64::from(rig.output_cells().0) * u64::from(rig.output_cells().1);
                let readout = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Readout);
                match event {
                    Event::GpuResetsToRestart => {
                        // CPU решил «сложить», а шейдер прочитал режим 1: обе стадии насчитали откат по всем ячейкам.
                        assert!(!matches!(step.outcome, FusedOutcome::Restarted { .. }));
                        let temporal = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Temporal);
                        assert_eq!(temporal.total("restart_cells"), cells, "{mode:?}: обновление памяти");
                        assert_eq!(readout.total("restart_cells"), cells, "{mode:?}: выдача");
                    }
                    Event::SoftRebase | Event::ZoomIn => {
                        let temporal = ZoneTable::read(&rig.readouts, DenoiseSummaryStage::Temporal);
                        assert_eq!(
                            temporal.total("rebase_cells"),
                            cells,
                            "{mode:?}: перевязка на кадре {index}"
                        );
                        assert_eq!(temporal.total("restart_cells"), 0, "{mode:?}");
                    }
                    Event::None | Event::ZoomOut | Event::MemoryReset => {}
                }
            },
        );
        assert_eq!(twin.len(), plain.len());
        for (index, (with_twins, without)) in twin.iter().zip(&plain).enumerate() {
            assert_eq!(
                (with_twins.restarted, with_twins.soft_rebase, with_twins.grid_carry),
                (without.restarted, without.soft_rebase, without.grid_carry),
                "{mode:?} кадр {index}: решения шумодава те же"
            );
            assert_eq!(
                with_twins.mosaic_bits, without.mosaic_bits,
                "{mode:?} кадр {index}: очищенная мозаика с близнецами обязана совпасть побитово"
            );
        }
        // Покрытие последовательности: рестарты, перевязка и перенос между сетками на самом деле были.
        assert!(plain[0].restarted && plain[11].restarted, "{mode:?}: рестарты");
        assert!(
            plain[3].soft_rebase && !plain[3].grid_carry,
            "{mode:?}: мягкая перевязка без переноса сетки"
        );
        assert!(
            plain[7].grid_carry && plain[9].grid_carry,
            "{mode:?}: перенос памяти между сетками"
        );
        // Какие стадии работали: горячие — на каждом кадре; обновление памяти — не на рестартах; чистка — если режим включён.
        for (index, hot, temporal, spatial) in ran_stages {
            assert!(hot, "{mode:?} кадр {index}: слой горячих пикселей включён");
            assert_eq!(
                temporal, !plain[index].restarted,
                "{mode:?} кадр {index}: обновление памяти не на рестарте"
            );
            assert_eq!(
                spatial,
                mode != FusedSpatialMode::Off,
                "{mode:?} кадр {index}: чистка только при включённом режиме"
            );
        }
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn twins_of_every_history_sampler_of_the_stand_profile_leave_the_picture_bit_identical_too() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    for sampler in [
        HistorySampler::Nearest,
        HistorySampler::Bilinear,
        HistorySampler::CatmullRom,
    ] {
        let mode = FusedSpatialMode::Bilateral3x3;
        let plain = run_sequence(
            &context,
            mode,
            Some(sampler),
            |_| DenoiseSummaryRequest::Off,
            |_, _, _, _| {},
        );
        let mut variants = Vec::new();
        let twin = run_sequence(
            &context,
            mode,
            Some(sampler),
            |_| collect(4, 4),
            |_, _, _, step| {
                let summaries = step.summaries.expect("запрошены сводки");
                if let DenoiseStageCollect::Ready(info) = summaries.readout {
                    variants.push(info.variant);
                }
            },
        );
        let expected_variant = match sampler {
            HistorySampler::Nearest => "nearest",
            HistorySampler::Bilinear => "bilinear",
            HistorySampler::CatmullRom => "catmull_rom",
        };
        assert!(variants.len() == SEQUENCE.len() && variants.iter().all(|name| *name == expected_variant));
        for (index, (with_twins, without)) in twin.iter().zip(&plain).enumerate() {
            assert_eq!(
                with_twins.mosaic_bits, without.mosaic_bits,
                "{sampler:?} кадр {index}: мозаика с близнецами обязана совпасть побитово"
            );
        }
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn twins_are_built_only_on_request_once_and_a_recreated_denoiser_starts_without_them() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = pipelines(&context);
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    let plain_built = pipelines(&context);
    assert_eq!(
        plain_built - baseline,
        20,
        "продуктовый профиль: ровно 20 обычных пайплайнов, как до слоя сводок"
    );
    assert!(!rig.gpu.has_denoise_summaries());
    // Кадры без сводок близнецов не строят; сбор до построения — отдельная ошибка, а не «нечего собирать».
    for frame in 0..3 {
        rig.step(&scene_frame(&rig, frame), DenoiseSummaryRequest::Off);
    }
    assert_eq!(
        pipelines(&context),
        plain_built,
        "слой выключен — ни одного лишнего пайплайна"
    );
    let mut readouts = DenoiseSummaryReadouts::new();
    assert!(matches!(
        rig.gpu.collect_denoise_summaries(0, &mut readouts),
        Err(QualityError::InvalidConfig { .. })
    ));

    rig.gpu.ensure_denoise_summaries().unwrap();
    assert!(rig.gpu.has_denoise_summaries());
    let with_twins = pipelines(&context);
    assert_eq!(
        with_twins - plain_built,
        7,
        "близнецы: горячие 1 + память 1 (Catmull–Rom) + выдача 1 + чистка 4 режима"
    );
    rig.gpu.ensure_denoise_summaries().unwrap();
    assert_eq!(pipelines(&context), with_twins, "идемпотентно");
    for (columns, rows) in [(4, 4), (1, 1), (32, 32)] {
        rig.step(&scene_frame(&rig, 5), collect(columns, rows));
    }
    rig.step(&scene_frame(&rig, 6), DenoiseSummaryRequest::Off);
    assert_eq!(
        pipelines(&context),
        with_twins,
        "смена сетки и кадры без сводок пайплайнов не добавляют"
    );
    drop(rig);
    assert_eq!(pipelines(&context), baseline, "ничего не течёт");

    // Пересозданный шумодав (смена размера, снятие видеопамяти) — новый, без близнецов; сводки строятся заново и работают.
    let mut recreated = SummaryRig::new(&context, RigConfig::product(SENSOR));
    assert!(
        !recreated.gpu.has_denoise_summaries(),
        "новый шумодав близнецов не наследует"
    );
    recreated.gpu.ensure_denoise_summaries().unwrap();
    assert!(recreated.gpu.has_denoise_summaries());
    recreated.step(&scene_frame(&recreated, 0), collect(4, 4));
    let step = recreated.step(&scene_frame(&recreated, 1), collect(4, 4));
    let summaries = step.summaries.unwrap();
    assert!(matches!(summaries.hot, DenoiseStageCollect::Ready(_)));
    assert!(matches!(summaries.temporal, DenoiseStageCollect::Ready(_)));
    assert_eq!(
        ZoneTable::read(&recreated.readouts, DenoiseSummaryStage::Readout).total("memory_cells")
            + ZoneTable::read(&recreated.readouts, DenoiseSummaryStage::Readout).total("fresh_cells")
            + ZoneTable::read(&recreated.readouts, DenoiseSummaryStage::Readout).total("no_projection_cells")
            + ZoneTable::read(&recreated.readouts, DenoiseSummaryStage::Readout).total("mixed_clip_cells")
            + ZoneTable::read(&recreated.readouts, DenoiseSummaryStage::Readout).total("all_clipped_cells"),
        u64::from(recreated.output_cells().0) * u64::from(recreated.output_cells().1),
        "пересозданные близнецы дают настоящие числа"
    );
    support::assert_no_validation_errors(&context);
}

#[test]
fn the_stand_profile_builds_twins_for_every_history_sampler_and_the_product_profile_only_for_its_own() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = pipelines(&context);
    let mut config = RigConfig::product(SENSOR);
    config.profile = FusedPipelineProfile::All;
    let mut stand = SummaryRig::new(&context, config);
    let plain_built = pipelines(&context);
    stand.gpu.ensure_denoise_summaries().unwrap();
    assert_eq!(
        pipelines(&context) - plain_built,
        11,
        "стенд: горячие 1 + память 3 выборки + выдача 3 выборки + чистка 4 режима"
    );
    for sampler in [
        HistorySampler::Nearest,
        HistorySampler::Bilinear,
        HistorySampler::CatmullRom,
    ] {
        stand.gpu.set_temporal_params(TemporalParams {
            sampler,
            ..support::summary_rig::product_preset().temporal_params
        });
        assert!(
            stand.gpu.has_denoise_summaries(),
            "{sampler:?}: у стенда близнецы есть для любой выборки"
        );
    }
    drop(stand);

    // Продукт: выборка, которой нет у обычного набора, — близнецов тоже нет (и обычный пайплайн отказал бы так же).
    let mut product = SummaryRig::new(&context, RigConfig::product(SENSOR));
    product.gpu.ensure_denoise_summaries().unwrap();
    assert!(product.gpu.has_denoise_summaries());
    product.gpu.set_temporal_params(TemporalParams {
        sampler: HistorySampler::Nearest,
        ..support::summary_rig::product_preset().temporal_params
    });
    assert!(
        !product.gpu.has_denoise_summaries(),
        "выборка вне профиля: близнецов под неё нет"
    );
    let refusal = product.try_step_for_test(DenoiseSummaryRequest::Collect(support::summary_rig::grid(4, 4)));
    assert!(
        matches!(refusal, Err(QualityError::InvalidConfig { .. })),
        "{refusal:?}"
    );
    product
        .gpu
        .set_temporal_params(support::summary_rig::product_preset().temporal_params);
    assert!(
        product.gpu.has_denoise_summaries(),
        "вернули выборку — близнецы снова годятся"
    );
    drop(product);
    assert_eq!(pipelines(&context), baseline);
    support::assert_no_validation_errors(&context);
}

#[test]
fn a_stage_the_frame_did_not_run_reports_not_run_and_leaves_its_readout_untouched() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    // Горячие пиксели выключены, чистка выключена: на кадре работают только обновление памяти и выдача.
    let mut config = RigConfig::product(SENSOR);
    config.hot_enabled = false;
    config.spatial_mode = FusedSpatialMode::Off;
    let mut rig = SummaryRig::new(&context, config);
    rig.gpu.ensure_denoise_summaries().unwrap();
    let first = rig.step(&scene_frame(&rig, 0), collect(4, 4)).summaries.unwrap();
    assert_eq!(
        (first.hot, first.temporal, first.spatial),
        (
            DenoiseStageCollect::NotRun,
            DenoiseStageCollect::NotRun,
            DenoiseStageCollect::NotRun
        ),
        "рестарт без горячих пикселей и без чистки: работала только выдача"
    );
    assert!(matches!(first.readout, DenoiseStageCollect::Ready(_)));
    let second = rig.step(&scene_frame(&rig, 1), collect(4, 4)).summaries.unwrap();
    assert!(
        matches!(second.temporal, DenoiseStageCollect::Ready(_)),
        "сложение запускает обновление памяти"
    );
    assert_eq!(
        (second.hot, second.spatial),
        (DenoiseStageCollect::NotRun, DenoiseStageCollect::NotRun)
    );
    for stage in [DenoiseSummaryStage::Hot, DenoiseSummaryStage::Spatial] {
        assert!(
            rig.readouts.stage(stage).zone_map().is_none(),
            "{stage:?}: приёмник стадии, которой не было, не тронут"
        );
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn a_pending_summary_never_leaks_into_a_frame_without_summaries_or_after_a_rollback() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let request = collect(4, 4);
    // Кадр записан со сводкой и не собран: ждёт сбора.
    let slot_a = rig.record_frame(&scene_frame(&rig, 0), request, None).unwrap();
    let pending_in_slot_a = pending_stage_count(&rig, slot_a);
    assert!(pending_in_slot_a > 0);
    rig.gpu.collect_raw_slot(slot_a).unwrap();
    // Слот B — кадр без сводки; затем тот же слот A кадром без сводки снимает ожидание: чужие числа не достанутся.
    let slot_b = rig
        .record_frame(&scene_frame(&rig, 1), DenoiseSummaryRequest::Off, None)
        .unwrap();
    rig.gpu.collect_raw_slot(slot_b).unwrap();
    let slot_a_again = rig
        .record_frame(&scene_frame(&rig, 2), DenoiseSummaryRequest::Off, None)
        .unwrap();
    assert_eq!(slot_a_again, slot_a);
    for stage in DenoiseSummaryStage::ALL {
        assert!(
            !rig.gpu.denoise_summary_is_pending(stage, slot_a),
            "{stage:?}: ожидание снято кадром без сводки"
        );
    }
    // Сводки слота A записаны, отправлены и не собраны: их снял кадр без сводки — это ПОТЕРЯ, а не «стадии не было».
    assert_eq!(
        rig.gpu.denoise_summaries_uncollected_discarded(),
        pending_in_slot_a as u64,
        "каждая несобранная сводка слота посчитана ровно раз"
    );
    rig.gpu.collect_raw_slot(slot_a_again).unwrap();
    let nothing = rig
        .gpu
        .collect_denoise_summaries(slot_a_again, &mut rig.readouts)
        .unwrap();
    for stage in DenoiseSummaryStage::ALL {
        assert_eq!(nothing.stage(stage), DenoiseStageCollect::NotRun, "{stage:?}");
        assert!(
            rig.readouts.stage(stage).zone_map().is_none(),
            "{stage:?}: приёмник не тронут"
        );
    }

    // Откат отправки: кадр записан со сводкой, но не ушёл — ожидание снято без чтения.
    let slot_c = rig.record_frame(&scene_frame(&rig, 3), request, None).unwrap();
    assert!(
        DenoiseSummaryStage::ALL
            .iter()
            .any(|&stage| rig.gpu.denoise_summary_is_pending(stage, slot_c))
    );
    rig.gpu.note_frame_not_submitted();
    for stage in DenoiseSummaryStage::ALL {
        assert!(
            !rig.gpu.denoise_summary_is_pending(stage, slot_c),
            "{stage:?}: откат снял ожидание"
        );
    }
    assert_eq!(
        rig.gpu.denoise_summaries_uncollected_discarded(),
        pending_in_slot_a as u64,
        "откат отправки сводку не теряет: GPU её не писал, счёт потерь не растёт"
    );
    rig.gpu.collect_raw_slot(slot_c).unwrap();
    let after_rollback = rig.gpu.collect_denoise_summaries(slot_c, &mut rig.readouts).unwrap();
    for stage in DenoiseSummaryStage::ALL {
        assert_eq!(after_rollback.stage(stage), DenoiseStageCollect::NotRun, "{stage:?}");
    }
    support::assert_no_validation_errors(&context);
}

/// Сколько стадий ждут сбора на слоте.
fn pending_stage_count(rig: &SummaryRig, slot: usize) -> usize {
    DenoiseSummaryStage::ALL
        .iter()
        .filter(|&&stage| rig.gpu.denoise_summary_is_pending(stage, slot))
        .count()
}

#[test]
fn summaries_collected_in_time_are_not_counted_lost_and_a_never_collected_one_is_counted_when_its_slot_is_reused() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    rig.gpu.ensure_denoise_summaries().unwrap();
    let request = collect(4, 4);
    // Три кадра по кольцу из двух слотов, каждый собран вовремя: потерь нет.
    for index in 0..3 {
        let step = rig.step(&scene_frame(&rig, index), request);
        assert!(step.summaries.is_some());
    }
    assert_eq!(
        rig.gpu.denoise_summaries_uncollected_discarded(),
        0,
        "всё собрано вовремя"
    );

    // Кадр записан и отправлен, но его сводки не собраны (журнал их не забрал) — слот потом переписывает новый кадр.
    let lost_slot = rig.record_frame(&scene_frame(&rig, 3), request, None).unwrap();
    let recorded_stages = pending_stage_count(&rig, lost_slot);
    assert!(recorded_stages > 0);
    rig.gpu.collect_raw_slot(lost_slot).unwrap();
    let other_slot = rig.record_frame(&scene_frame(&rig, 4), request, None).unwrap();
    rig.gpu.collect_raw_slot(other_slot).unwrap();
    rig.gpu
        .collect_denoise_summaries(other_slot, &mut rig.readouts)
        .unwrap();
    assert_eq!(
        rig.gpu.denoise_summaries_uncollected_discarded(),
        0,
        "слот ещё не переписан"
    );
    let reused_slot = rig.record_frame(&scene_frame(&rig, 5), request, None).unwrap();
    assert_eq!(reused_slot, lost_slot);
    assert_eq!(
        rig.gpu.denoise_summaries_uncollected_discarded(),
        recorded_stages as u64,
        "потерянные сводки посчитаны по стадиям"
    );
    // Новый кадр слота собирается как обычно: счёт потерь его не задевает.
    rig.gpu.collect_raw_slot(reused_slot).unwrap();
    let collected = rig
        .gpu
        .collect_denoise_summaries(reused_slot, &mut rig.readouts)
        .unwrap();
    assert!(
        matches!(collected.temporal, DenoiseStageCollect::Ready(_))
            || matches!(collected.readout, DenoiseStageCollect::Ready(_))
    );
    assert_eq!(
        rig.gpu.denoise_summaries_uncollected_discarded(),
        recorded_stages as u64
    );
    support::assert_no_validation_errors(&context);
}

#[test]
fn a_request_without_twins_is_refused_before_the_denoiser_takes_the_frame_facts() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    rig.step(&scene_frame(&rig, 0), DenoiseSummaryRequest::Off);
    let outcome_before = rig.gpu.last_outcome().clone();
    let refusal = rig.record_frame(&scene_frame(&rig, 1), collect(4, 4), None);
    assert!(
        matches!(refusal, Err(QualityError::InvalidConfig { .. })),
        "{refusal:?}"
    );
    assert_eq!(
        rig.gpu.last_outcome(),
        &outcome_before,
        "отказ до записи: итог последнего кадра и память шумодава не тронуты"
    );
    // Тот же шумодав продолжает работать: следующий кадр без сводок складывается с памятью первого.
    let step = rig.step(&scene_frame(&rig, 2), DenoiseSummaryRequest::Off);
    assert!(
        matches!(step.outcome, FusedOutcome::Folded { .. }),
        "{:?}",
        step.outcome
    );
    support::assert_no_validation_errors(&context);
}
