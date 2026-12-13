//! Сводки стадий шумодава (слой «Denoise & Motion») в «чёрном ящике» на настоящем `VulkanDisplayBackend` (RADV, headless):
//! flight-recorder 04, пакет P4. Продуктовая видеоцепочка `1080p60` (пространственный проход `chroma_half3x3`) и `4K60`
//! (только временной слой).
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * на каждый отправленный шаг видео с шумодавом — записи тех стадий, что кадр РЕАЛЬНО запустил (горячие пиксели,
//!   выдача, пространственный проход; временная память — только сложенные кадры, на кадре начала памяти её нет), с ключом
//!   именно этого кадра и с формой, которую заявляет стадия (группа 14×14 у временной);
//! * картинка файла побитово та же с включённым слоем и без него на всём прогоне: начало памяти, смена плана зума с
//!   переносом памяти в новую сетку (`1080p`), последний кадр `4K60`;
//! * слой выключен: близнецы не строятся (число пайплайнов то же, что без журнала), сводок шумодава нет, события основы
//!   на месте; слой включён — пайплайнов больше (положительный контроль);
//! * журнал сходится со старыми счётчиками шумодава и параметров на полностью журналированном прогоне со сводками.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod denoise_stage_rig;
mod flight_journal_rig;
mod flight_summary_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod zoom_switch_rig;

use std::collections::BTreeSet;

use denoise_stage_rig::{STAGES, by_seq, denoise_and_processing, denoise_only, probe};
use flight_journal_rig::JournalFile;
use frame_journal::{JournalSink, LayerSet};
use gpu_vulkan::live_objects::LiveObjectKind;
use render_loop::viewfinder::ViewfinderDiagnostics;
use zoom_switch_rig::{
    AFTER_ZOOM_FRAMES, FrameShot, SceneNoise, ScenePattern, Stabilization, SwitchBench, SwitchGeometry, WIDE_FRAMES,
};

/// Что вернул прогон сцены.
struct Run {
    shots: Vec<FrameShot>,
    file: Option<JournalFile>,
    diagnostics: ViewfinderDiagnostics,
    /// Живых пайплайнов сразу после взвода и после всех кадров.
    pipelines: (usize, usize),
}

/// Прогон: `frames` кадров сцены `pattern`; `layers` — слои журнала (`None` — журнал выключен); зум `2×` после
/// `WIDE_FRAMES` кадров, если `zoom` (смена плана и перенос памяти в новую сетку). Картинка читается после каждого кадра.
fn play(pattern: zoom_switch_rig::SceneGenerator, frames: usize, layers: Option<LayerSet>, zoom: bool) -> Option<Run> {
    let probe = layers.map(|layers| probe("denoise-summary-run", layers, 4));
    let sink = probe.as_ref().map_or_else(JournalSink::disabled, |probe| probe.sink());
    let mut rig = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Generated(pattern),
        None,
        Stabilization::Off,
        None,
        sink,
    )?;
    let count = |rig: &SwitchBench| {
        rig.bench
            .backend
            .context()
            .live_objects()
            .count(LiveObjectKind::Pipeline)
    };
    let at_arm = count(&rig);
    let mut shots = Vec::new();
    if zoom {
        shots.extend(rig.frames(WIDE_FRAMES));
        rig.set_zoom(2.0);
        shots.extend(rig.frames(frames - WIDE_FRAMES));
    } else {
        shots.extend(rig.frames(frames));
    }
    let after_frames = count(&rig);
    let diagnostics = rig.finish_reporting();
    Some(Run {
        shots,
        file: probe.map(|probe| probe.finish()),
        diagnostics,
        pipelines: (at_arm, after_frames),
    })
}

fn seqs_of(file: &JournalFile, stage: &str) -> BTreeSet<u64> {
    by_seq(file, stage).into_keys().collect()
}

/// Сводки каждой стадии лежат ровно на тех кадрах, где кадр запустил стадию (по записи `denoise_frame` кадра), и
/// описывают форму, которую заявляет стадия.
fn assert_stage_summaries_follow_the_steps(file: &JournalFile) -> StageFacts {
    assert_eq!(file.records_lost, 0, "полосы не теряли записей");
    let frames = file.of_kind("denoise_frame");
    let steps = file.of_kind("video_step");
    assert!(
        !frames.is_empty() && frames.len() == steps.len(),
        "по записи шумодава на шаг"
    );
    let expected = |keep: &dyn Fn(&serde_json::Value) -> bool| -> BTreeSet<u64> {
        frames
            .iter()
            .filter(|frame| keep(frame))
            .map(|frame| frame["seq"].as_u64().expect("seq"))
            .collect()
    };
    let ran = |frame: &serde_json::Value| matches!(frame["outcome"].as_str(), Some("folded" | "restarted"));
    let expect_hot = expected(&|frame| ran(frame) && frame["policy"]["layers"]["hot_pixels"] == true);
    let expect_temporal = expected(&|frame| frame["outcome"] == "folded");
    let expect_readout = expected(&|frame| ran(frame));
    let expect_spatial = expected(&|frame| ran(frame) && frame["policy"]["layers"]["spatial"] != "off");

    assert_eq!(
        seqs_of(file, "denoise_hot"),
        expect_hot,
        "горячие пиксели: кадры сводок"
    );
    assert_eq!(
        seqs_of(file, "denoise_temporal"),
        expect_temporal,
        "временная память: только сложенные кадры, на кадре начала памяти стадии нет"
    );
    assert_eq!(seqs_of(file, "denoise_readout"), expect_readout, "выдача: кадры сводок");
    assert_eq!(
        seqs_of(file, "denoise_spatial"),
        expect_spatial,
        "пространственный проход: кадры сводок"
    );
    // Форма стадии: единица — ячейка, группа временной стадии — выход плитки 14×14, у остальных — группа прохода.
    for stage in STAGES {
        for (seq, summary) in by_seq(file, stage) {
            assert_eq!(summary.record["unit"], "cell", "{stage} кадра {seq}");
            assert!(summary.columns >= 1 && summary.rows >= 1, "{stage} кадра {seq}");
            if stage == "denoise_temporal" {
                assert_eq!(
                    summary.group,
                    [14, 14],
                    "группа временной стадии — ВЫХОД плитки, а не 16×16 нитей"
                );
            }
        }
    }
    StageFacts {
        spatial_variants: by_seq(file, "denoise_spatial")
            .values()
            .map(|summary| summary.record["variant"].as_str().expect("вариант").to_owned())
            .collect(),
        contexts: frames
            .iter()
            .map(|frame| frame["policy"]["context"].as_str().expect("контекст").to_owned())
            .collect(),
        spatial_modes: frames
            .iter()
            .map(|frame| frame["policy"]["layers"]["spatial"].as_str().expect("режим").to_owned())
            .collect(),
        folded: expect_temporal.len(),
    }
}

/// Что цепочка заявила о себе в записях шумодава.
struct StageFacts {
    spatial_variants: BTreeSet<String>,
    contexts: BTreeSet<String>,
    spatial_modes: BTreeSet<String>,
    /// Сколько кадров сложено (то есть сколько записей `denoise_temporal`).
    folded: usize,
}

fn assert_same_pictures(on: &[FrameShot], off: &[FrameShot], what: &str) {
    assert_eq!(on.len(), off.len());
    for (index, (with, without)) in on.iter().zip(off).enumerate() {
        assert!(
            with.image.pixels == without.image.pixels,
            "{what}: картинка кадра {index} со сводками отличается от картинки без них"
        );
    }
}

#[test]
fn the_product_1080p60_chain_has_each_stage_summary_on_the_frames_that_ran_the_stage_and_the_picture_is_untouched() {
    let frames = WIDE_FRAMES + AFTER_ZOOM_FRAMES;
    let (Some(on), Some(off)) = (
        play(
            denoise_stage_rig::scenes::static_texture,
            frames,
            Some(denoise_only()),
            true,
        ),
        play(denoise_stage_rig::scenes::static_texture, frames, None, true),
    ) else {
        return;
    };
    let file = on.file.as_ref().expect("журнал");
    let facts = assert_stage_summaries_follow_the_steps(file);

    // Продуктовая цепочка 1080p60: Smart Chroma (`chroma_half3x3`), все четыре стадии есть.
    assert_eq!(facts.contexts, BTreeSet::from(["video_1080p".to_owned()]));
    assert_eq!(facts.spatial_modes, BTreeSet::from(["chroma_half3x3".to_owned()]));
    assert_eq!(
        facts.spatial_variants,
        BTreeSet::from(["chroma_half_3x3".to_owned()]),
        "вариант шейдера пространственного прохода — продуктовый"
    );
    for stage in STAGES {
        assert!(
            !by_seq(file, stage).is_empty(),
            "{stage}: на продуктовой цепочке сводки есть"
        );
    }
    // Прогон содержит то, ради чего сравнивается картинка: начало памяти, перенос памяти в новую сетку зума.
    assert_eq!(
        on.diagnostics.denoise.frames_restarted, 1,
        "память началась на первом кадре"
    );
    assert_eq!(
        on.diagnostics.denoise.frames_grid_carried, 1,
        "смена плана зума перенесла память в новую сетку"
    );
    assert!(facts.folded > 100, "сложено кадров: {}", facts.folded);
    // Картинка, записанная в файл, побитово та же со слоем и без него на КАЖДОМ кадре.
    assert_same_pictures(&on.shots, &off.shots, "1080p60");
}

#[test]
fn the_product_4k60_chain_has_temporal_only_summaries_and_the_same_last_picture() {
    // 4K тяжёл: короткий прогон, картинка читается один раз в конце (читать каждый кадр — сотни мегабайт).
    const FRAMES: usize = 8;
    let run = |layers: Option<LayerSet>| -> Option<(Run, Vec<u32>)> {
        let probe = layers.map(|layers| probe("denoise-summary-4k", layers, 4));
        let sink = probe.as_ref().map_or_else(JournalSink::disabled, |probe| probe.sink());
        let mut rig = SwitchBench::start_scene_sized(
            SwitchGeometry::UHD_4K,
            SceneNoise::Noisy,
            ScenePattern::Generated(denoise_stage_rig::scenes::static_texture),
            None,
            Stabilization::Off,
            None,
            sink,
        )?;
        for _ in 0..FRAMES - 1 {
            rig.frame_without_picture();
        }
        let last = rig.frame();
        let picture: Vec<u32> = last
            .image
            .pixels
            .iter()
            .flat_map(|pixel| pixel.map(f32::to_bits))
            .collect();
        let diagnostics = rig.finish_reporting();
        Some((
            Run {
                shots: Vec::new(),
                file: probe.map(|probe| probe.finish()),
                diagnostics,
                pipelines: (0, 0),
            },
            picture,
        ))
    };
    let (Some((on, picture_on)), Some((_, picture_off))) = (run(Some(denoise_only())), run(None)) else {
        return;
    };
    let file = on.file.as_ref().expect("журнал");
    let facts = assert_stage_summaries_follow_the_steps(file);
    assert_eq!(facts.contexts, BTreeSet::from(["video_4k60".to_owned()]));
    assert_eq!(
        facts.spatial_modes,
        BTreeSet::from(["off".to_owned()]),
        "на 4K60 пространственный проход выключен"
    );
    assert!(
        by_seq(file, "denoise_spatial").is_empty(),
        "выключенная стадия сводок не оставляет"
    );
    for stage in ["denoise_hot", "denoise_readout"] {
        assert_eq!(by_seq(file, stage).len(), FRAMES, "{stage}: на каждый кадр");
    }
    assert_eq!(
        by_seq(file, "denoise_temporal").len(),
        FRAMES - 1,
        "временная стадия: все кадры, кроме первого (начало памяти)"
    );
    assert!(
        picture_on == picture_off,
        "последняя картинка 4K60 со сводками отличается от картинки без них"
    );
}

#[test]
fn with_the_layer_off_no_twins_are_built_and_no_denoise_summaries_exist_while_the_layer_on_builds_them() {
    const FRAMES: usize = 12;
    let (Some(without_journal), Some(layer_off), Some(layer_on)) = (
        play(denoise_stage_rig::scenes::static_texture, FRAMES, None, false),
        // Журнал включён, слоёв нет вовсе: события основы остаются, близнецов никто не просит.
        play(
            denoise_stage_rig::scenes::static_texture,
            FRAMES,
            Some(LayerSet::empty()),
            false,
        ),
        play(
            denoise_stage_rig::scenes::static_texture,
            FRAMES,
            Some(denoise_only()),
            false,
        ),
    ) else {
        return;
    };
    let off_file = layer_off.file.as_ref().expect("журнал");
    for stage in STAGES {
        assert!(
            by_seq(off_file, stage).is_empty(),
            "{stage}: слой выключен — сводок нет"
        );
    }
    assert!(off_file.of_kind("denoise_align").is_empty());
    assert_eq!(
        off_file.events("denoise_reset").len() as u64,
        layer_off.diagnostics.denoise.frames_restarted,
        "события основы на месте при выключенном слое"
    );
    assert!(
        off_file.events("shader_summary_unavailable").is_empty(),
        "выключенный слой не просит сводок, значит и отказывать нечему: {:?}",
        off_file.events("shader_summary_unavailable")
    );
    // Те же пайплайны, что без журнала: ни одного близнеца (ни на взводе, ни при ленивом создании шумодава).
    assert_eq!(layer_off.pipelines, without_journal.pipelines);
    // Память совмещения та же.
    assert_eq!(
        layer_off.diagnostics.denoise.alignment_gpu_bytes,
        without_journal.diagnostics.denoise.alignment_gpu_bytes
    );
    // Положительный контроль: слой включён — близнецы построены, пайплайнов больше, а плитки совмещения сняты.
    assert!(
        layer_on.pipelines.1 > layer_off.pipelines.1,
        "слой включён — пайплайнов больше: {:?} против {:?}",
        layer_on.pipelines,
        layer_off.pipelines
    );
    // E10: и со слоем память совмещения в диагностике та же — буферы копии плиток журнала в неё не входят.
    assert_eq!(
        layer_on.diagnostics.denoise.alignment_gpu_bytes, layer_off.diagnostics.denoise.alignment_gpu_bytes,
        "слой включён — диагностика памяти совмещения от журнала не зависит"
    );
    let aligns_with_tiles = layer_on
        .file
        .as_ref()
        .expect("журнал")
        .of_kind("denoise_align")
        .iter()
        .filter(|align| {
            align
                .get("tiles")
                .and_then(|tiles| tiles.as_array())
                .is_some_and(|tiles| !tiles.is_empty())
        })
        .count();
    assert!(aligns_with_tiles > 0, "слой включён — плитки сняты, буферы копии были");
    assert!(!by_seq(layer_on.file.as_ref().expect("журнал"), "denoise_readout").is_empty());
}

/// Соседний слой строит СВОИ близнецов, а слой шумодава добавляет только свои: оба вместе — пайплайнов больше, чем один
/// соседний, и сводки шумодава у соседнего одного нет.
#[test]
fn the_neighbour_layer_alone_builds_no_denoise_twins_and_the_denoise_layer_adds_its_own() {
    const FRAMES: usize = 8;
    let neighbour = LayerSet::empty().with(frame_journal::JournalLayer::ProcessingZoom);
    let (Some(alone), Some(both)) = (
        play(
            denoise_stage_rig::scenes::static_texture,
            FRAMES,
            Some(neighbour),
            false,
        ),
        play(
            denoise_stage_rig::scenes::static_texture,
            FRAMES,
            Some(denoise_and_processing()),
            false,
        ),
    ) else {
        return;
    };
    let alone_file = alone.file.as_ref().expect("журнал");
    for stage in STAGES {
        assert!(by_seq(alone_file, stage).is_empty(), "{stage}: слой шумодава выключен");
    }
    assert!(
        !alone_file.of_kind("shader_summary").is_empty(),
        "а сводки соседнего слоя есть"
    );
    assert!(
        both.pipelines.1 > alone.pipelines.1,
        "слой шумодава добавил близнецов: {:?} против {:?}",
        both.pipelines,
        alone.pipelines
    );
}

/// Сверка журнала со старыми счётчиками на полностью журналированном прогоне со сводками: журнал с ВСЕМИ слоями, смена
/// плана зума, счётчики берутся после сбора всех слотов (механизм P3: `assert_journal_matches_old_counters`).
#[test]
fn a_fully_journaled_run_with_summaries_reconciles_with_the_old_counters() {
    let frames = WIDE_FRAMES + AFTER_ZOOM_FRAMES;
    let probe = probe("denoise-summary-reconcile", denoise_and_processing(), 4);
    let Some(mut rig) = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Generated(denoise_stage_rig::scenes::static_texture),
        None,
        Stabilization::Off,
        None,
        probe.sink(),
    ) else {
        return;
    };
    rig.frames(WIDE_FRAMES);
    rig.set_zoom(2.0);
    rig.frames(frames - WIDE_FRAMES);
    let plan_switches = rig
        .bench
        .probe()
        .video_zoom_plan
        .map(|plan| plan.switches)
        .expect("диагностика плана");
    let diagnostics = rig.finish_reporting();
    let file = probe.finish();

    assert_eq!(
        file.records_lost, 0,
        "ни одна полоса не теряла записей, хотя сводок на кадр теперь больше"
    );
    let denoise = &diagnostics.denoise;
    let frames_of = file.of_kind("denoise_frame");
    let count = |predicate: &dyn Fn(&serde_json::Value) -> bool| {
        frames_of.iter().filter(|frame| predicate(frame)).count() as u64
    };
    assert_eq!(count(&|frame| frame["outcome"] == "folded"), denoise.frames_folded);
    assert_eq!(
        count(&|frame| frame["outcome"] == "restarted"),
        denoise.frames_restarted
    );
    assert_eq!(file.events("denoise_reset").len() as u64, denoise.frames_restarted);
    assert_eq!(
        count(&|frame| frame["fold"]["grid_carry"] == true),
        denoise.frames_grid_carried
    );
    assert_eq!(
        file.of_kind("denoise_align")
            .iter()
            .filter(|align| align["status"] == "fallback_reset")
            .count() as u64,
        denoise.gpu_fallback_resets
    );
    // Сводки шумодава не нарушили сверку: на каждый сложенный кадр — временная сводка, на каждый шаг — выдача.
    assert_eq!(by_seq(&file, "denoise_temporal").len() as u64, denoise.frames_folded);
    assert_eq!(by_seq(&file, "denoise_readout").len(), file.of_kind("video_step").len());
    // План зума и параметры: счётчик смен селектора и счётчик пересчётов параметров против записей.
    assert_eq!(file.of_kind("zoom_plan_changed").len() as u64, plan_switches);
    assert!(plan_switches >= 1, "смена плана была: иначе сверка пуста");
    assert_eq!(
        file.of_kind("processing_params").len() as u64,
        diagnostics.counters.params_resolved,
        "записи параметров против счётчика `params_resolved`"
    );
}

/// Шумодав пересоздаётся посреди взвода (смена размера кадра, снятие видеопамяти): у нового шумодава близнецов нет, а
/// канал взвод не менял. Правду «близнецы построены» знает владелец, поэтому кадры на новом шумодаве снова со сводками, а
/// отказа нет (урок 01a, `a_denoiser_recreated_mid_arm_gets_its_levels_twins_back_and_no_step_fails`).
#[test]
fn a_denoiser_recreated_mid_arm_gets_its_denoise_twins_back_and_no_step_fails() {
    // Кадры, записанные на уходящем шумодаве и ещё не собранные к его снятию, теряют сводки вместе с ним (потеря сводки,
    // а не шага). Слотов в кольце — три.
    const LOST_AT_MOST: usize = 3;
    const BEFORE: usize = 6;
    const AFTER_EACH: usize = 8;
    let probe = probe("denoise-recreated", denoise_only(), 4);
    let Some(mut rig) = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Generated(denoise_stage_rig::scenes::static_texture),
        None,
        Stabilization::Off,
        None,
        probe.sink(),
    ) else {
        return;
    };
    rig.frames(BEFORE);
    // Дважды: и первое пересоздание, и повторное после того, как близнецы нового уже построены.
    for _ in 0..2 {
        rig.bench.backend.retire_viewfinder_denoiser_for_tests();
        rig.frames(AFTER_EACH);
    }
    let diagnostics = rig.finish_reporting();
    let file = probe.finish();

    assert_eq!(
        diagnostics.denoise.frames_restarted, 3,
        "первый кадр потока и по кадру на каждый новый шумодав: пересоздание действительно было"
    );
    let steps = file.of_kind("video_step");
    assert_eq!(steps.len(), BEFORE + 2 * AFTER_EACH, "шаг на кадр");
    assert!(
        steps.iter().all(|step| step["outcome"] == "submitted"),
        "пересоздание шумодава не сорвало ни одного шага"
    );
    assert!(file.events("isp_record_failed").is_empty());
    assert!(
        file.events("shader_summary_unavailable").is_empty(),
        "пересоздание — не отказ сводок: {:?}",
        file.events("shader_summary_unavailable")
    );
    let step_seqs: Vec<u64> = steps.iter().map(|step| step["seq"].as_u64().expect("seq")).collect();
    let may_be_lost = |index: usize| {
        let before_retire = |end: usize| (end - LOST_AT_MOST..end).contains(&index);
        before_retire(BEFORE) || before_retire(BEFORE + AFTER_EACH)
    };
    for stage in ["denoise_hot", "denoise_readout", "denoise_spatial"] {
        let present = seqs_of(&file, stage);
        let missing: Vec<u64> = step_seqs
            .iter()
            .enumerate()
            .filter(|&(index, seq)| !present.contains(seq) && !may_be_lost(index))
            .map(|(_, &seq)| seq)
            .collect();
        assert!(
            missing.is_empty(),
            "{stage}: кадры без сводки, хотя близнецы нового шумодава должны быть достроены: {missing:?} (есть {present:?})"
        );
        assert!(
            present.contains(step_seqs.last().expect("шаги")),
            "{stage}: последний кадр на новом шумодаве со сводкой"
        );
    }
    // Временная память на кадре начала памяти нового шумодава пуста, зато дальше сводки временной стадии снова идут.
    let temporal = seqs_of(&file, "denoise_temporal");
    assert!(
        step_seqs[step_seqs.len() - 3..]
            .iter()
            .all(|seq| temporal.contains(seq)),
        "после второго пересоздания временная память снова сложена и сводки есть: {temporal:?}"
    );
}
