//! Шумодав и план зума в «чёрном ящике» на настоящем `VulkanDisplayBackend` (RADV, headless): flight-recorder 04,
//! слои «Denoise & Motion» и «Обработка и зум», записи `denoise_frame`, `denoise_align`, события `denoise_reset` и
//! `denoise_gpu_reset`, `zoom_plan`, `zoom_plan_changed`.
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * на каждый отправленный шаг видео — ровно одна запись `denoise_frame` с его ключом;
//! * журнал сходится со старыми счётчиками шумодава за полностью журналированный прогон: сложено, начато заново (и
//!   событие `denoise_reset` на каждое начало), перенос памяти в новую сетку, «нет движения», сбросы и перевязки GPU
//!   против `denoise_align`;
//! * `history.frames_held` растёт на единицу на сложенных кадрах и равен единице на кадре начала памяти;
//! * причина сброса — запрос, сохранённый для кадра, а не причина из учёта: перезапуск потока называет `stream_restarted`
//!   на первом кадре нового потока;
//! * смена плана зума даёт `zoom_plan_changed` на первом кадре чёткого плана; запись `zoom_plan` каждого шага несёт
//!   план и кроп, с которым шаг собран;
//! * слой выключен — записей слоя нет, а события основы `denoise_reset` остаются.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod zoom_switch_rig;

use std::collections::BTreeSet;

use camera_contract::geometry::SensorOrientation;
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, LayerSet};
use render_loop::viewfinder::ViewfinderDiagnostics;
use serde_json::Value;
use zoom_switch_rig::{AFTER_ZOOM_FRAMES, SENSOR, SceneNoise, ScenePattern, Stabilization, SwitchBench, WIDE_FRAMES};

/// Журнал с обоими слоями и запасом полосы `processing`: за прогон записей больше, чем стандартные 256 мест.
fn probe_with_layers(label: &str, layers: LayerSet) -> JournalProbe {
    JournalProbe::recording_with(
        label,
        JournalDesired::enabled(layers),
        JournalConfig {
            processing_queue_capacity: 4096,
            // Сводки шумодава и «Обработки и зума» вместе — около десяти записей на шаг: запас, чтобы сверка не зависела
            // от скорости потока записи.
            summary_queue_capacity: 512,
            ..JournalProbe::quick_config()
        },
    )
}

fn both_layers() -> LayerSet {
    LayerSet::empty()
        .with(JournalLayer::Denoise)
        .with(JournalLayer::ProcessingZoom)
}

/// Что вернул прогон «10 кадров на `1×`, зум `2×`, кадры до чёткого плана».
struct ZoomRun {
    file: JournalFile,
    diagnostics: ViewfinderDiagnostics,
    /// Сколько раз селектор менял план к концу прогона (до снятия взвода: после него диагностика плана пуста).
    plan_switches: u64,
}

fn play_zoom_run(label: &str, layers: LayerSet) -> Option<ZoomRun> {
    let probe = probe_with_layers(label, layers);
    let mut rig = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Textured,
        None,
        Stabilization::Off,
        None,
        probe.sink(),
    )?;
    rig.frames(WIDE_FRAMES);
    rig.set_zoom(2.0);
    rig.frames(AFTER_ZOOM_FRAMES);
    let plan_switches = rig.bench.probe().video_zoom_plan.map(|plan| plan.switches);
    let diagnostics = rig.finish_reporting();
    Some(ZoomRun {
        file: probe.finish(),
        diagnostics,
        plan_switches: plan_switches.expect("диагностика плана"),
    })
}

fn seq_of(record: &Value) -> u64 {
    record["seq"].as_u64().expect("seq")
}

fn count_where(records: &[&Value], predicate: impl Fn(&Value) -> bool) -> u64 {
    records.iter().filter(|record| predicate(record)).count() as u64
}

/// Журнал против старых счётчиков шумодава за полностью журналированный прогон (каждое сопоставление проверено по коду:
/// `finish_submitted` для сложено/начато/перенос/«нет движения», `record_solver_stats` для вердиктов GPU).
fn assert_journal_matches_old_counters(file: &JournalFile, diagnostics: &ViewfinderDiagnostics) {
    assert_eq!(file.records_lost, 0, "полоса не теряла записей");
    let steps = file.of_kind("video_step");
    let frames = file.of_kind("denoise_frame");
    assert!(steps.iter().all(|step| step["outcome"] == "submitted"));
    assert_eq!(frames.len(), steps.len(), "по записи шумодава на отправленный шаг");
    let step_keys: BTreeSet<(u64, i64)> = steps
        .iter()
        .map(|step| (seq_of(step), step["sensor_ns"].as_i64().expect("sensor_ns")))
        .collect();
    let frame_keys: BTreeSet<(u64, i64)> = frames
        .iter()
        .map(|frame| (seq_of(frame), frame["sensor_ns"].as_i64().expect("sensor_ns")))
        .collect();
    assert_eq!(
        frame_keys, step_keys,
        "записи шумодава лежат на ключах шагов, без повторов"
    );
    assert_eq!(frame_keys.len(), frames.len());

    let denoise = &diagnostics.denoise;
    let outcome = |name: &'static str| move |record: &Value| record["outcome"] == name;
    assert_eq!(
        count_where(&frames, outcome("folded")),
        denoise.frames_folded,
        "сложено: журнал против счётчика"
    );
    assert_eq!(
        count_where(&frames, outcome("restarted")),
        denoise.frames_restarted,
        "начато заново: журнал против счётчика"
    );
    assert_eq!(
        file.events("denoise_reset").len() as u64,
        denoise.frames_restarted,
        "событие основы на каждое начало памяти"
    );
    assert_eq!(
        count_where(&frames, |record| record["fold"]["grid_carry"] == true),
        denoise.frames_grid_carried,
        "перенос памяти в новую сетку: журнал против счётчика"
    );
    assert_eq!(
        count_where(&frames, |record| {
            matches!(
                record["restart"]["reason"].as_str(),
                Some("motion_unavailable" | "motion_unreliable")
            )
        }),
        denoise.frames_motion_unavailable,
        "нет движения: журнал против счётчика"
    );

    // Решения GPU: вердикты совмещения против счётчиков решателя.
    let aligns = file.of_kind("denoise_align");
    let align_count = |predicate: fn(&Value) -> bool| aligns.iter().filter(|record| predicate(record)).count() as u64;
    assert_eq!(
        align_count(|record| record["status"] == "fallback_reset"),
        denoise.gpu_fallback_resets
    );
    assert_eq!(
        file.events("denoise_gpu_reset").len() as u64,
        denoise.gpu_fallback_resets,
        "событие основы на каждый сброс GPU"
    );
    assert_eq!(
        align_count(|record| record["soft_rebase"] == true),
        denoise.soft_rebases
    );
    assert_eq!(
        align_count(|record| record["promoted_keyframe"] == true),
        denoise.keyframe_promotions
    );
    // Разбор выбора модели согласован с самой моделью; где F-тест не проводился (перенос, отказ, согласных мало для
    // гомографии), оба поля есть и равны null. Числа самого теста сверяет `motion-vulkan` на известных плитках.
    let threshold = motion_vulkan::inline_model_f_threshold();
    let min_perspective_inliers = u64::from(camera_motion::MotionConfig::default().image.min_perspective_inliers);
    for record in &aligns {
        let fields = record.as_object().expect("запись — объект");
        assert!(
            fields.contains_key("model_f_ratio") && fields.contains_key("model_rss_perspective"),
            "{record}"
        );
        let ratio = record["model_f_ratio"].as_f64();
        assert_eq!(
            ratio.is_some(),
            record["model_rss_perspective"].as_f64().is_some(),
            "{record}"
        );
        let too_few = record["inlier_tiles"].as_u64().expect("счётчик") < min_perspective_inliers;
        match (record["model"].as_str(), ratio) {
            (Some("perspective"), Some(ratio)) => assert!(ratio >= threshold, "{record}"),
            (Some("affine"), Some(ratio)) => assert!(ratio < threshold && !too_few, "{record}"),
            (Some("affine" | "perspective"), None) => {}
            (_, ratio) => assert_eq!(ratio, None, "{record}"),
        }
    }
    assert_eq!(
        align_count(|record| record["status"] == "applied_image_fit" && record["model"] == "translation"),
        denoise.translation_fallbacks
    );
    // Вердикт принадлежит кадру того же ключа, что и шаг.
    for align in &aligns {
        let key = (seq_of(align), align["sensor_ns"].as_i64().expect("sensor_ns"));
        assert!(
            step_keys.contains(&key),
            "вердикт совмещения лежит на ключе шага: {align}"
        );
    }
}

#[test]
fn every_submitted_step_has_exactly_one_denoise_frame_and_the_counts_match_the_old_counters() {
    let Some(run) = play_zoom_run("flight-denoise-counts", both_layers()) else {
        return;
    };
    assert_eq!(
        run.file.of_kind("video_step").len(),
        WIDE_FRAMES + AFTER_ZOOM_FRAMES,
        "шаг на кадр"
    );
    assert_journal_matches_old_counters(&run.file, &run.diagnostics);
    // Прогон не пустой для сверки: перенос памяти на смене плана и повышение ключевого кадра были.
    assert_eq!(
        run.diagnostics.denoise.frames_grid_carried, 1,
        "одна смена плана — один перенос"
    );
    assert!(run.diagnostics.denoise.frames_folded > 100);
}

/// Быстрая панорама, которой гироскоп не видит: решатель на GPU то не верит картинке и берёт гироскоп, то сбрасывает
/// память. Журнал называет и вердикт GPU, и то, что процессор узнал о нём кадром позже (замена ответа движения).
#[test]
fn a_pan_the_gyro_does_not_see_gives_gpu_verdicts_that_match_the_counters_and_name_the_missing_anchor() {
    let probe = probe_with_layers("flight-denoise-pan", both_layers());
    let Some(mut rig) = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::PanningBumps {
            bumps: zoom_switch_rig::BUMP_GRID,
            px_per_frame: 8.0,
            pan_starts_after_frame: 15,
        },
        None,
        Stabilization::Off,
        None,
        probe.sink(),
    ) else {
        return;
    };
    rig.frames(60);
    let diagnostics = rig.finish_reporting();
    let file = probe.finish();
    assert_journal_matches_old_counters(&file, &diagnostics);
    assert!(
        diagnostics.denoise.gpu_fallback_resets > 0 && diagnostics.denoise.translation_fallbacks > 0,
        "сцена обязана вызывать решения GPU (иначе сверка пуста): {:?}",
        diagnostics.denoise
    );

    // Каждый сброс GPU через 1–4 кадра даёт перезапуск процессора «нет движения», и журнал называет причину
    // отсутствия опоры: сброс на GPU, а не безликое `different_stream`.
    let frames = file.of_kind("denoise_frame");
    for gpu_reset in file.events("denoise_gpu_reset") {
        let seq = seq_of(gpu_reset);
        let follow_up = frames
            .iter()
            .find(|frame| frame["outcome"] == "restarted" && (seq + 1..=seq + 4).contains(&seq_of(frame)))
            .unwrap_or_else(|| panic!("после сброса GPU на кадре {seq} память не перезапущена"));
        assert_eq!(follow_up["restart"]["reason"], "motion_unavailable", "{follow_up}");
        assert_eq!(follow_up["restart"]["motion"], "different_stream", "{follow_up}");
        assert_eq!(
            follow_up["restart"]["anchor_missing"], "gpu_fallback_reset",
            "{follow_up}"
        );
        assert!(
            gpu_reset["required_inliers"]
                .as_u64()
                .is_some_and(|required| required > gpu_reset["inlier_tiles"].as_u64().unwrap_or(0)),
            "сброс GPU несёт числа решателя: годных плиток меньше требуемого: {gpu_reset}"
        );
    }
    // Каждое «нет движения» объяснено: ни одного перезапуска без названной причины опоры.
    for frame in frames
        .iter()
        .filter(|frame| frame["restart"]["reason"] == "motion_unavailable")
    {
        assert!(frame["restart"].get("anchor_missing").is_some(), "{frame}");
    }
}

#[test]
fn history_grows_by_one_per_folded_frame_and_starts_at_one_when_memory_restarts() {
    let Some(run) = play_zoom_run("flight-denoise-history", both_layers()) else {
        return;
    };
    let frames = run.file.of_kind("denoise_frame");
    assert!(frames.len() > 20);
    let mut previous_held: Option<u64> = None;
    let mut folds_checked = 0;
    for frame in &frames {
        let held = frame["history"]["frames_held"].as_u64().expect("frames_held");
        match frame["outcome"].as_str().expect("outcome") {
            "restarted" => assert_eq!(held, 1, "на кадре начала памяти она состоит из него одного: {frame}"),
            "folded" => {
                let before = previous_held.expect("перед сложением есть память");
                assert_eq!(
                    held,
                    before + 1,
                    "сложенный кадр добавляет в историю один кадр: {frame}"
                );
                folds_checked += 1;
            }
            other => panic!("на этом стенде исход `{other}` не ожидается: {frame}"),
        }
        previous_held = Some(held);
        assert!(
            frame["history"]["limit"].as_u64().expect("limit") >= 2,
            "предел накопления — настоящая ручка шумодава: {frame}"
        );
    }
    assert!(folds_checked > 10, "история копилась: {folds_checked}");
}

#[test]
fn the_first_frame_restarts_without_a_cause_and_the_folded_frames_carry_motion_noise_and_knobs() {
    let Some(run) = play_zoom_run("flight-denoise-shape", both_layers()) else {
        return;
    };
    let frames = run.file.of_kind("denoise_frame");
    let first = frames[0];
    assert_eq!(first["outcome"], "restarted");
    assert_eq!(first["restart"]["reason"], "first_frame");
    assert!(
        first["restart"].get("cause").is_none(),
        "у первого кадра потока запроса сброса нет: {first}"
    );
    let resets = run.file.events("denoise_reset");
    assert_eq!(resets[0]["seq"], first["seq"], "событие основы на том же кадре");
    assert_eq!(resets[0]["reason"], "first_frame");

    let folded = frames
        .iter()
        .find(|frame| frame["outcome"] == "folded")
        .expect("есть сложенный кадр");
    assert_eq!(folded["policy"]["state"], "active");
    assert_eq!(folded["policy"]["layers"]["temporal"], true);
    assert_eq!(folded["planned_gpu_mode"], "fold");
    let noise = &folded["noise"];
    assert_eq!(
        noise["source"], "device_table",
        "стенд даёт таблицу устройства: {noise}"
    );
    assert!(
        noise["iso"].as_u64().is_some() && noise["exposure_ns"].as_i64().is_some(),
        "{noise}"
    );
    let shot = noise["shot"].as_array().expect("дробовой шум по четырём каналам");
    assert_eq!(shot.len(), 4);
    assert!(
        shot.iter().all(|value| value.as_f64().is_some_and(|v| v > 0.0)),
        "{noise}"
    );
    assert!(
        noise["averaging_factor"].as_f64().is_some_and(|factor| factor >= 1.0),
        "{noise}"
    );
    let knobs = &folded["knobs"]["temporal"];
    assert!(
        knobs["strictness_sigmas"].as_f64().is_some_and(|sigmas| sigmas > 0.0),
        "ручки временного слоя из пресета: {knobs}"
    );
}

#[test]
fn the_zoom_plan_record_of_each_step_carries_the_plan_and_the_switch_comes_on_the_first_sharp_frame() {
    let Some(run) = play_zoom_run("flight-denoise-zoom", both_layers()) else {
        return;
    };
    let file = &run.file;
    let steps = file.of_kind("video_step");
    let plans = file.of_kind("zoom_plan");
    assert_eq!(plans.len(), steps.len(), "план на каждый шаг видео");
    assert_eq!(
        plans.iter().map(|plan| seq_of(plan)).collect::<Vec<_>>(),
        steps.iter().map(|step| seq_of(step)).collect::<Vec<_>>(),
        "по порядку шагов"
    );
    let first_sharp = plans
        .iter()
        .position(|plan| plan["kind"] == "sharp")
        .expect("за покой зума цепочка перешла на чёткий план");
    assert!(plans[..first_sharp].iter().all(|plan| plan["kind"] == "wide"));
    assert!(plans[first_sharp..].iter().all(|plan| plan["kind"] == "sharp"));
    assert_eq!(plans[0]["source"], "ingest_book");
    let wide_width = plans[0]["crop"][2].as_f64().expect("ширина кропа");
    let sharp_width = plans[first_sharp]["crop"][2].as_f64().expect("ширина кропа");
    assert!(
        sharp_width < wide_width,
        "чёткий план читает меньший участок сенсора: {sharp_width} против {wide_width}"
    );
    assert_eq!(plans[0]["zoom"].as_f64(), Some(1.0));
    assert_eq!(plans.last().expect("план")["zoom"].as_f64(), Some(2.0));

    let changes = file.of_kind("zoom_plan_changed");
    assert_eq!(changes.len(), 1, "одна смена вида: {changes:?}");
    assert_eq!(
        (changes[0]["from"].clone(), changes[0]["to"].clone()),
        ("wide".into(), "sharp".into())
    );
    assert_eq!(
        seq_of(changes[0]),
        seq_of(plans[first_sharp]),
        "смена записана на первом кадре чёткого плана"
    );
    assert_eq!(
        changes.len() as u64,
        run.plan_switches,
        "смены в журнале против счётчика селектора (прогон дослан до конца)"
    );
    assert_eq!(changes[0]["switches"].as_u64(), Some(run.plan_switches));
}

#[test]
fn a_restarted_stream_names_the_request_kept_for_the_frame_and_not_a_first_frame() {
    let probe = probe_with_layers("flight-denoise-stream-restart", both_layers());
    let Some(mut rig) = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Textured,
        None,
        Stabilization::Off,
        None,
        probe.sink(),
    ) else {
        return;
    };
    rig.frames(WIDE_FRAMES);
    // Поток камеры закрывается и открывается заново (та же камера): шумодав узнаёт об этом раньше кадра нового потока.
    rig.bench.stream.producer().end_stream(rig.bench.epoch);
    rig.idle_ticks(4);
    rig.bench.epoch = rig
        .bench
        .stream
        .producer()
        .begin_stream(std::sync::Arc::new(lens_flip_rig::passport_for(
            "2",
            SENSOR,
            SensorOrientation::Degrees90,
        )))
        .epoch;
    rig.frames_that_reached_output(8);
    rig.finish();
    let file = probe.finish();

    let changes = file.of_kind("stream_change");
    assert_eq!(
        changes
            .iter()
            .filter(|change| change["cause"] == "stream_inactive")
            .count(),
        1,
        "уход потока — одна запись, а не по записи на каждый тик простоя: {changes:?}"
    );
    let reopened: Vec<_> = changes
        .iter()
        .filter(|change| change["cause"] == "new_passport")
        .collect();
    assert_eq!(
        reopened.len(),
        2,
        "паспорт нового потока: первый кадр и кадр после переоткрытия"
    );
    assert_eq!(reopened[1]["camera"], "2");
    let first_new_seq = reopened[1]["seq"].as_u64().expect("seq первого кадра нового потока");
    assert!(
        reopened[1]["generation"].as_u64() > reopened[0]["generation"].as_u64(),
        "поколение выросло: {reopened:?}"
    );

    let frames = file.of_kind("denoise_frame");
    let on_first_new = frames
        .iter()
        .find(|frame| seq_of(frame) == first_new_seq)
        .expect("запись шумодава на первом кадре нового потока");
    assert_eq!(on_first_new["outcome"], "restarted", "{on_first_new}");
    assert_eq!(
        on_first_new["restart"]["cause"], "stream_restarted",
        "причина — запрос, сохранённый для кадра: {on_first_new}"
    );
    let reset = file
        .events("denoise_reset")
        .into_iter()
        .find(|event| seq_of(event) == first_new_seq)
        .expect("событие сброса на том же кадре");
    assert_eq!(reset["cause"], "stream_restarted");
}

#[test]
fn with_the_denoise_layer_off_only_the_base_reset_events_remain() {
    let layers = LayerSet::empty().with(JournalLayer::ProcessingZoom);
    let Some(run) = play_zoom_run("flight-denoise-layer-off", layers) else {
        return;
    };
    let file = &run.file;
    assert!(
        file.of_kind("denoise_frame").is_empty(),
        "слой выключен — записей кадров нет"
    );
    assert!(file.of_kind("denoise_align").is_empty(), "и вердиктов совмещения нет");
    assert_eq!(
        file.events("denoise_reset").len() as u64,
        run.diagnostics.denoise.frames_restarted,
        "события основы остаются при выключенном слое"
    );
    assert_eq!(
        file.events("denoise_gpu_reset").len() as u64,
        run.diagnostics.denoise.gpu_fallback_resets
    );
    assert!(
        !file.of_kind("zoom_plan").is_empty(),
        "соседний слой включён — его записи на месте"
    );
}

/// Шумодав выключен владельцем и включён снова посреди записи: пока он выключен, каждый шаг называет обход
/// (`bypassed`, политика `manual_off`, слоёв нет, памяти нет); включённый снова шумодав — пересозданный после снятия
/// видеопамяти, и пустая память первого кадра называет именно это.
#[test]
fn switching_the_denoiser_off_and_on_gives_bypassed_steps_and_names_the_recreation_after_the_vram_release() {
    use render_loop::backend::DisplayBackend as _;
    use render_loop::config::ViewfinderDenoiseMode;
    use render_loop::viewfinder::ViewfinderCommand;
    const PHASE: usize = 8;
    let probe = probe_with_layers("flight-denoise-off-on", both_layers());
    let Some(mut rig) = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Textured,
        None,
        Stabilization::Off,
        None,
        probe.sink(),
    ) else {
        return;
    };
    rig.frames(PHASE);
    rig.bench
        .backend
        .apply_viewfinder_command(ViewfinderCommand::SetDenoiseMode(ViewfinderDenoiseMode::Off));
    rig.frames(PHASE);
    rig.bench
        .backend
        .apply_viewfinder_command(ViewfinderCommand::SetDenoiseMode(
            ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
        ));
    rig.frames(PHASE);
    let diagnostics = rig.finish_reporting();
    let file = probe.finish();

    let frames = file.of_kind("denoise_frame");
    assert_eq!(frames.len(), 3 * PHASE, "по записи на каждый шаг, включая обходы");
    let bypassed: Vec<_> = frames[PHASE..2 * PHASE].to_vec();
    for frame in &bypassed {
        assert_eq!(frame["outcome"], "bypassed", "{frame}");
        assert_eq!(frame["policy"]["state"], "manual_off", "{frame}");
        assert_eq!(frame["policy"]["layers"]["temporal"], false, "{frame}");
        assert_eq!(frame["policy"]["layers"]["spatial"], "off", "{frame}");
        assert_eq!(frame["history"]["frames_held"], 0, "памяти нет: {frame}");
        assert!(frame.get("restart").is_none() && frame.get("fold").is_none(), "{frame}");
        assert!(
            frame.get("planned_gpu_mode").is_none(),
            "обход — GPU-прохода временного слоя нет, режима в записи нет: {frame}"
        );
    }
    let first_again = frames[2 * PHASE];
    assert_eq!(first_again["outcome"], "restarted", "{first_again}");
    assert_eq!(first_again["policy"]["state"], "active");
    assert_eq!(first_again["restart"]["reason"], "first_frame");
    assert_eq!(first_again["planned_gpu_mode"], "restart", "{first_again}");
    assert_eq!(
        first_again["restart"]["cause"], "recreated_after_vram_release",
        "{first_again}"
    );
    assert_eq!(
        first_again["history"]["frames_held"], 1,
        "память началась с этого кадра"
    );
    let resets = file.events("denoise_reset");
    assert_eq!(
        resets.len(),
        2,
        "первый кадр прогона и первый кадр после включения: {resets:?}"
    );
    assert_eq!(seq_of(resets[1]), seq_of(first_again));
    assert_eq!(resets[1]["cause"], "recreated_after_vram_release");
    assert_journal_matches_old_counters(&file, &diagnostics);
}
