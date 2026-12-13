//! Стенд E10 «журнал не меняет поведение камеры» (flight-recorder 04, пакет F2): один и тот же сценарий на настоящем
//! `VulkanDisplayBackend` (RADV, headless) прогоняется трижды — без журнала, с журналом только в основе и с журналом со
//! слоями `denoise` + `processing_zoom` на сетке сводок 8×8 (плитки совмещения копируются, близнецы сводок построены).
//!
//! Что сравнивается (всё должно совпасть БИТ В БИТ, без допусков):
//! * картинка выхода цепочки на КАЖДОМ кадре (хеш `f32::to_bits` всех пикселей), вид плана зума, число смен плана и
//!   размер обработанной области на каждом кадре;
//! * счётчики шумодава: сложено, начато заново, перенос сетки, «нет движения», «нет модели шума», мягкие перевязки,
//!   сбросы видеокарты, повышения опорного кадра, откаты на сдвиг, причина последнего сброса;
//! * память шумодава и совмещения (`denoise_gpu_bytes`, `alignment_gpu_bytes`), число пересчётов параметров ISP.
//!
//! Стенд не должен пройти вхолостую: в прогоне со слоями проверяется, что записи были (совмещение с плитками и сбросы
//! видеокарты на панораме, обход и пересоздание на «выкл → вкл», смена плана на зуме, сводки всех стадий на сетке 8×8,
//! потерь записей нет). Базовая линия: прогон без журнала повторяется — если он не равен сам себе, стенд недетерминирован
//! и сравнение ничего не доказывает.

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

use denoise_stage_rig::{STAGES, denoise_and_processing, probe};
use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::summaries_of_stage;
use frame_journal::{JournalSink, LayerSet};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::ViewfinderDenoiseMode;
use render_loop::viewfinder::ViewfinderCommand;
use render_loop::viewfinder::ViewfinderDiagnostics;
use zoom_switch_rig::{BUMP_GRID, FrameShot, SceneNoise, ScenePattern, Stabilization, SwitchBench, WIDE_FRAMES};

/// Сторона сетки сводок прогона со слоями.
const GRID_SIDE: u32 = 8;
/// Кадров в каждой фазе сценария «выкл → вкл».
const PHASE: usize = 8;

/// Сценарий прогона: сцена и расписание команд. Кадры сцены — чистая функция номера кадра, поэтому три прогона получают
/// побитово одни и те же кадры.
#[derive(Debug, Clone, Copy)]
enum Scenario {
    /// Быстрая панорама, которой гироскоп (неподвижный) не видит: решатель на видеокарте сбрасывает память.
    Pan,
    /// Шумодав выключается владельцем и включается снова: обход, снятие и пересоздание.
    OffOn,
    /// Зум `2×` после покоя: смена плана зума и перенос памяти в новую сетку.
    ZoomSwitch,
    /// Всё вместе: панорама, зум, выкл → вкл шумодава (сбросы видеокарты рядом со сменой плана и обходом).
    Everything,
}

impl Scenario {
    const ALL: [Scenario; 4] = [
        Scenario::Pan,
        Scenario::OffOn,
        Scenario::ZoomSwitch,
        Scenario::Everything,
    ];

    fn pattern(self) -> ScenePattern {
        match self {
            Scenario::Pan | Scenario::Everything => ScenePattern::PanningBumps {
                bumps: BUMP_GRID,
                px_per_frame: 8.0,
                pan_starts_after_frame: 15,
            },
            Scenario::OffOn | Scenario::ZoomSwitch => ScenePattern::Textured,
        }
    }
}

/// Всё, что наблюдается снаружи на одном кадре цепочки.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameFacts {
    /// Хеш пикселей картинки выхода (по битам `f32`) вместе с её размером.
    picture: u64,
    /// План зума, обработавший кадр, и число его смен к этому кадру.
    plan: String,
    switches: u64,
    /// Размер обработанной области.
    processed: (u32, u32),
}

/// Счётчики и память шумодава в конце прогона (после снятия взвода: собраны все слоты).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DenoiseFacts {
    frames_folded: u64,
    frames_restarted: u64,
    frames_grid_carried: u64,
    frames_motion_unavailable: u64,
    frames_bypassed_no_noise: u64,
    soft_rebases: u64,
    gpu_fallback_resets: u64,
    keyframe_promotions: u64,
    translation_fallbacks: u64,
    last_reset_cause: String,
    denoise_gpu_bytes: u64,
    alignment_gpu_bytes: u64,
}

/// Итог одного прогона.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outcome {
    frames: Vec<FrameFacts>,
    denoise: DenoiseFacts,
    /// Число смен плана зума на конец прогона (до снятия взвода: после него диагностика плана пуста).
    plan_switches: u64,
    /// Пересчётов параметров ISP за прогон.
    params_resolved: u64,
}

/// Хеш FNV-1a 64 бита: порядок байтов фиксирован, результат не зависит от платформы.
fn fnv1a(words: impl IntoIterator<Item = u32>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for word in words {
        for byte in word.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn facts_of(shot: &FrameShot) -> FrameFacts {
    let image = &shot.image;
    let size = [image.width, image.height].into_iter();
    let pixels = image
        .pixels
        .iter()
        .flat_map(|pixel| pixel.iter().map(|channel| channel.to_bits()));
    FrameFacts {
        picture: fnv1a(size.chain(pixels)),
        plan: format!("{:?}", shot.kind),
        switches: shot.switches,
        processed: shot.processed,
    }
}

fn denoise_facts_of(diagnostics: &ViewfinderDiagnostics) -> DenoiseFacts {
    let denoise = &diagnostics.denoise;
    DenoiseFacts {
        frames_folded: denoise.frames_folded,
        frames_restarted: denoise.frames_restarted,
        frames_grid_carried: denoise.frames_grid_carried,
        frames_motion_unavailable: denoise.frames_motion_unavailable,
        frames_bypassed_no_noise: denoise.frames_bypassed_no_noise,
        soft_rebases: denoise.soft_rebases,
        gpu_fallback_resets: denoise.gpu_fallback_resets,
        keyframe_promotions: denoise.keyframe_promotions,
        translation_fallbacks: denoise.translation_fallbacks,
        last_reset_cause: format!("{:?}", denoise.last_reset_cause),
        denoise_gpu_bytes: denoise.denoise_gpu_bytes,
        alignment_gpu_bytes: denoise.alignment_gpu_bytes,
    }
}

fn set_denoise_mode(rig: &mut SwitchBench, mode: ViewfinderDenoiseMode) {
    rig.bench
        .backend
        .apply_viewfinder_command(ViewfinderCommand::SetDenoiseMode(mode));
}

/// Расписание сценария: кадры и команды. Возвращает факты по каждому кадру.
fn run_script(rig: &mut SwitchBench, scenario: Scenario) -> Vec<FrameShot> {
    let mut shots = Vec::new();
    match scenario {
        Scenario::Pan => shots.extend(rig.frames(60)),
        Scenario::OffOn => {
            shots.extend(rig.frames(PHASE));
            set_denoise_mode(rig, ViewfinderDenoiseMode::Off);
            shots.extend(rig.frames(PHASE));
            set_denoise_mode(rig, ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3);
            shots.extend(rig.frames(PHASE));
        }
        Scenario::ZoomSwitch => {
            shots.extend(rig.frames(WIDE_FRAMES));
            rig.set_zoom(2.0);
            shots.extend(rig.frames(40));
        }
        Scenario::Everything => {
            shots.extend(rig.frames(20));
            rig.set_zoom(2.0);
            shots.extend(rig.frames(40));
            set_denoise_mode(rig, ViewfinderDenoiseMode::Off);
            shots.extend(rig.frames(PHASE));
            set_denoise_mode(rig, ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3);
            shots.extend(rig.frames(12));
        }
    }
    shots
}

/// Прогон сценария с приёмником журнала `sink`.
fn play(scenario: Scenario, sink: JournalSink) -> Option<Outcome> {
    let mut rig = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        scenario.pattern(),
        None,
        Stabilization::Off,
        None,
        sink,
    )?;
    let shots = run_script(&mut rig, scenario);
    let plan_switches = rig
        .bench
        .probe()
        .video_zoom_plan
        .expect("диагностика плана зума")
        .switches;
    let diagnostics = rig.finish_reporting();
    Some(Outcome {
        frames: shots.iter().map(facts_of).collect(),
        denoise: denoise_facts_of(&diagnostics),
        plan_switches,
        params_resolved: diagnostics.counters.params_resolved,
    })
}

/// Первое расхождение двух прогонов, словами: какой кадр и какие счётчики.
fn first_difference(reference: &Outcome, other: &Outcome) -> Option<String> {
    if reference.frames.len() != other.frames.len() {
        return Some(format!(
            "число кадров: {} против {}",
            reference.frames.len(),
            other.frames.len()
        ));
    }
    if let Some(index) = (0..reference.frames.len()).find(|index| reference.frames[*index] != other.frames[*index]) {
        return Some(format!(
            "кадр {index}: {:?} против {:?}",
            reference.frames[index], other.frames[index]
        ));
    }
    if reference.denoise != other.denoise {
        return Some(format!(
            "счётчики шумодава: {:?} против {:?}",
            reference.denoise, other.denoise
        ));
    }
    if (reference.plan_switches, reference.params_resolved) != (other.plan_switches, other.params_resolved) {
        return Some(format!(
            "смены плана / пересчёты параметров: ({}, {}) против ({}, {})",
            reference.plan_switches, reference.params_resolved, other.plan_switches, other.params_resolved
        ));
    }
    None
}

/// Прогон со слоями: журнал и итог.
fn play_journaled(scenario: Scenario, layers: LayerSet, label: &str) -> Option<(Outcome, JournalFile)> {
    let probe: JournalProbe = probe(label, layers, GRID_SIDE);
    let outcome = play(scenario, probe.sink())?;
    Some((outcome, probe.finish()))
}

/// Стенд не прошёл вхолостую: в прогоне со слоями записи о том, что сценарий должен был вызвать, есть.
fn assert_the_layered_run_was_not_vacuous(scenario: Scenario, outcome: &Outcome, file: &JournalFile) -> String {
    assert_eq!(file.records_lost, 0, "{scenario:?}: потерь записей быть не должно");
    // Сводки всех четырёх стадий на сетке 8×8: близнецы построены и их результат прочитан.
    for stage in STAGES {
        let summaries = summaries_of_stage(file, stage);
        assert!(!summaries.is_empty(), "{scenario:?}: сводок стадии {stage} нет");
        assert!(
            summaries
                .iter()
                .all(|summary| summary.columns <= u64::from(GRID_SIDE) && summary.rows <= u64::from(GRID_SIDE)),
            "{scenario:?}: сетка сводок {stage} не больше 8×8"
        );
    }
    let distinct_pictures = outcome
        .frames
        .iter()
        .map(|frame| frame.picture)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    assert!(
        distinct_pictures * 2 > outcome.frames.len(),
        "{scenario:?}: картинки кадров различаются (шум и движение), хеш не вырожден: {distinct_pictures} из {}",
        outcome.frames.len()
    );
    let aligns = file.of_kind("denoise_align");
    let with_tiles = aligns
        .iter()
        .filter(|align| align["tiles"].as_array().is_some_and(|tiles| tiles.len() == 24))
        .count();
    assert!(
        with_tiles > 0,
        "{scenario:?}: плитки совмещения скопированы (слой включён): {}",
        aligns.len()
    );
    let gpu_resets = aligns
        .iter()
        .filter(|align| align["status"] == "fallback_reset")
        .count();
    let bypassed = file
        .of_kind("denoise_frame")
        .iter()
        .filter(|frame| frame["outcome"] == "bypassed")
        .count();
    let plan_changes = file.of_kind("zoom_plan_changed").len();
    match scenario {
        Scenario::Pan => assert!(
            gpu_resets > 0 && outcome.denoise.gpu_fallback_resets > 0,
            "{scenario:?}: реальные сбросы видеокарты: журнал {gpu_resets}, счётчик {}",
            outcome.denoise.gpu_fallback_resets
        ),
        Scenario::OffOn => {
            assert_eq!(
                bypassed, PHASE,
                "{scenario:?}: обходом названа каждая запись выключенной фазы"
            );
            assert!(
                file.events("denoise_reset")
                    .iter()
                    .any(|reset| reset["cause"] == "recreated_after_vram_release"),
                "{scenario:?}: пересоздание после снятия видеопамяти названо"
            );
        }
        Scenario::ZoomSwitch => assert!(
            plan_changes > 0 && outcome.plan_switches > 0,
            "{scenario:?}: смена плана зума: журнал {plan_changes}, счётчик {}",
            outcome.plan_switches
        ),
        Scenario::Everything => assert!(
            gpu_resets > 0 && bypassed == PHASE && plan_changes > 0,
            "{scenario:?}: сбросы видеокарты {gpu_resets}, обход {bypassed}, смены плана {plan_changes}"
        ),
    }
    format!(
        "запись совмещения {} (с плитками {with_tiles}, сбросов видеокарты {gpu_resets}), обходов {bypassed}, смен плана {plan_changes}, \
         сводок {}, различных картинок {distinct_pictures}",
        aligns.len(),
        STAGES
            .iter()
            .map(|stage| summaries_of_stage(file, stage).len().to_string())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[test]
fn the_journal_changes_nothing_about_the_picture_the_counters_or_the_memory_in_any_scenario() {
    for scenario in Scenario::ALL {
        let label = |what: &str| format!("e10-{what}-{scenario:?}");
        let Some(reference) = play(scenario, JournalSink::disabled()) else {
            return;
        };
        // Базовая линия: без журнала сценарий повторяется бит в бит. Иначе стенд сам недетерминирован.
        let repeat = play(scenario, JournalSink::disabled()).expect("GPU был в первом прогоне");
        assert_eq!(
            first_difference(&reference, &repeat),
            None,
            "{scenario:?}: прогон без журнала не равен самому себе — сравнение с журналом ничего не доказывает"
        );
        // Журнал только в основе: события основы пишутся, слоёв нет.
        let (base_only, base_file) =
            play_journaled(scenario, LayerSet::empty(), &label("base")).expect("GPU был в первом прогоне");
        assert!(
            base_file.of_kind("denoise_align").is_empty() && base_file.of_kind("shader_summary").is_empty(),
            "{scenario:?}: без слоёв записей слоёв нет"
        );
        assert!(
            !base_file.events("denoise_reset").is_empty(),
            "{scenario:?}: основа пишет события (первый кадр прогона — сброс процессора)"
        );
        assert_eq!(
            first_difference(&reference, &base_only),
            None,
            "{scenario:?}: журнал только в основе изменил поведение"
        );
        // Журнал со слоями на сетке 8×8.
        let (layered, layered_file) =
            play_journaled(scenario, denoise_and_processing(), &label("layers")).expect("GPU был в первом прогоне");
        let evidence = assert_the_layered_run_was_not_vacuous(scenario, &layered, &layered_file);
        assert_eq!(
            first_difference(&reference, &layered),
            None,
            "{scenario:?}: журнал со слоями изменил поведение"
        );
        eprintln!(
            "E10 {scenario:?}: кадров {}, смен плана {}, сброс процессора {}, сброс видеокарты {}, перенос сетки {}, пересчётов {}",
            reference.frames.len(),
            reference.plan_switches,
            reference.denoise.frames_restarted,
            reference.denoise.gpu_fallback_resets,
            reference.denoise.frames_grid_carried,
            reference.params_resolved
        );
        eprintln!("E10 {scenario:?}, прогон со слоями: {evidence}");
    }
}
