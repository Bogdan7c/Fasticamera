//! Сводка «уровней» (стадия `front_levels`) в «чёрном ящике» на настоящем `VulkanDisplayBackend` (RADV, headless):
//! flight-recorder 01a, пакет R2, решение владельца FR22. Уровни отдают ОБА прохода, которые эту работу делают:
//! передний проход видоискателя (шумодав выключен, вариант `front_pass_*`) и первый проход слитого шумодава (шумодав
//! включён, вариант `denoise_pack_*`). Для журнала это одна стадия слоя «Обработка и зум».
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * на каждый принятый шаг видео — ровно одна сводка `front_levels` и одна `video_tail` с одним и тем же `seq`; вариант
//!   `front_pass_*` при выключенном шумодаве и `denoise_pack_*` при включённом;
//! * пересвеченный (выше уровня белого сенсора) участок даёт `sensor_clipped_cells` ровно в зонах под ним и ноль в
//!   остальных — на обоих проходах;
//! * сводка каждого кадра описывает его собственную сцену, а не соседнюю (чередование сцен, обе дороги);
//! * картинка цепочки побитово та же с включённым слоем и без него — на обеих дорогах (обе стадии включены);
//! * слой выключен: сводок нет, а число пайплайнов то же, что без журнала, на обеих дорогах;
//! * шумодав пересоздан посреди взвода (смена размера кадра, снятие видеопамяти): все шаги идут, сводки после
//!   пересоздания возвращаются, отказа записи ISP нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod flight_journal_rig;
mod flight_summary_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::BTreeSet;

use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::{Geometry, Scene, SensorRect, Summary, SummaryStand, bench_config, summaries_of_stage};
use frame_journal::{JournalLayer, JournalSink, LayerSet};
use gpu_vulkan::live_objects::LiveObjectKind;
use render_loop::config::{RenderLoopConfig, ViewfinderDenoiseMode};
use viewfinder_rig::CellValues;

/// Имена пяти полей уровней (словарь `isp-vulkan`, здесь продублирован как внешний контракт записи).
const LEVELS_FIELDS: [&str; 5] = [
    "sensor_clipped_cells",
    "below_black_cells",
    "wb_clipped_cells",
    "level_q1023_sum",
    "shading_gain_q256_sum",
];

/// Какая дорога уровней работает: от неё зависит имя варианта в записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LevelsRoad {
    /// Шумодав видоискателя включён (умолчание стенда): первый проход шумодава.
    DenoisePack,
    /// Шумодав выключен: передний проход.
    FrontPass,
}

impl LevelsRoad {
    const BOTH: [Self; 2] = [Self::DenoisePack, Self::FrontPass];

    fn config(self) -> RenderLoopConfig {
        let mut config = bench_config();
        if self == Self::FrontPass {
            config.viewfinder.denoise.mode = ViewfinderDenoiseMode::Off;
        }
        config
    }

    /// Начало имени варианта записи этой дороги.
    fn variant_prefix(self) -> &'static str {
        match self {
            Self::DenoisePack => "denoise_pack_",
            Self::FrontPass => "front_pass_",
        }
    }
}

fn zoom_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::ProcessingZoom)
}

fn mid_grey() -> CellValues {
    CellValues {
        red: 300,
        green: 300,
        blue: 300,
    }
}

/// Белый сенсор: все каналы на уровне белого — ячейки «пересвечены на сенсоре».
fn sensor_white() -> CellValues {
    CellValues {
        red: 1023,
        green: 1023,
        blue: 1023,
    }
}

const LEFT_HALF: SensorRect = SensorRect {
    x0: 0,
    y0: 0,
    x1: 960,
    y1: 1440,
};
const RIGHT_HALF: SensorRect = SensorRect {
    x0: 960,
    y0: 0,
    x1: 1920,
    y1: 1440,
};

/// Чётные кадры — пересвет слева, нечётные — справа.
fn left_then_right(index: usize) -> usize {
    index % 2
}

fn alternating_scenes() -> Vec<Scene> {
    vec![
        Scene::with_patch(mid_grey(), LEFT_HALF, sensor_white()),
        Scene::with_patch(mid_grey(), RIGHT_HALF, sensor_white()),
    ]
}

fn levels(file: &JournalFile) -> Vec<Summary> {
    summaries_of_stage(file, "front_levels")
}

fn pipelines_alive(stand: &SummaryStand) -> usize {
    stand.backend.context().live_objects().count(LiveObjectKind::Pipeline)
}

/// Сумма поля по левой и правой половинам сетки (колонки до середины / после).
fn left_and_right(summary: &Summary, field: &str) -> (u64, u64) {
    let values = summary.field(field);
    let half = summary.columns / 2;
    let mut sums = (0, 0);
    for row in 0..summary.rows {
        for column in 0..summary.columns {
            let value = values[usize::try_from(row * summary.columns + column).expect("зона")];
            if column < half {
                sums.0 += value;
            } else {
                sums.1 += value;
            }
        }
    }
    sums
}

// ---- 1. по сводке уровней на каждый шаг, рядом со сводкой хвоста, нужного варианта ----

#[test]
fn every_submitted_step_has_one_levels_and_one_tail_summary_of_the_same_frame_on_both_roads() {
    const FRAMES: usize = 8;
    for road in LevelsRoad::BOTH {
        let probe = JournalProbe::recording_with_layers("levels-every-step", zoom_layer(), 4);
        let Some(mut stand) = SummaryStand::start_configured(
            probe.sink(),
            vec![Scene::flat(mid_grey())],
            |_| 0,
            Geometry::DEFAULT,
            road.config(),
        ) else {
            return;
        };
        stand.deliver_frames(FRAMES);
        stand.finish();
        let file = probe.finish();

        let steps = file.of_kind("video_step");
        assert_eq!(steps.len(), FRAMES, "{road:?}: шаг на кадр");
        assert!(
            steps.iter().all(|step| step["outcome"] == "submitted"),
            "{road:?}: все шаги приняты"
        );
        let found = levels(&file);
        let tails = summaries_of_stage(&file, "video_tail");
        assert_eq!(found.len(), steps.len(), "{road:?}: по сводке уровней на шаг");
        assert_eq!(tails.len(), steps.len(), "{road:?}: и по сводке хвоста на шаг");
        let keys = |list: &[Summary]| list.iter().map(|s| (s.seq, s.sensor_ns)).collect::<BTreeSet<_>>();
        assert_eq!(
            keys(&found),
            keys(&tails),
            "{road:?}: обе стадии описывают одни и те же кадры"
        );
        assert_eq!(found.len(), keys(&found).len(), "{road:?}: ключи не повторяются");
        for summary in &found {
            assert_eq!(summary.record["stage"], "front_levels");
            assert_eq!(summary.record["unit"], "cell", "{}", summary.record);
            let variant = summary.record["variant"].as_str().expect("вариант");
            assert!(
                variant.starts_with(road.variant_prefix()),
                "{road:?}: вариант `{variant}` не той дороги"
            );
            assert_eq!((summary.columns, summary.rows), (4, 4), "{}", summary.record);
            for field in LEVELS_FIELDS {
                assert_eq!(
                    summary.field(field).len(),
                    16,
                    "{road:?}: поле `{field}` по числу на зону"
                );
            }
            assert!(
                summary.field("level_q1023_sum").iter().all(|&sum| sum > 0),
                "{road:?}: яркость серого кадра посчитана: {}",
                summary.record
            );
        }
    }
}

// ---- 2. известное содержимое ----

#[test]
fn a_sensor_over_exposed_half_is_clipped_only_in_its_zones_on_both_roads() {
    for road in LevelsRoad::BOTH {
        let probe = JournalProbe::recording_with_layers("levels-content", zoom_layer(), 4);
        let scenes = vec![Scene::with_patch(mid_grey(), LEFT_HALF, sensor_white())];
        let Some(mut stand) =
            SummaryStand::start_configured(probe.sink(), scenes, |_| 0, Geometry::DEFAULT, road.config())
        else {
            return;
        };
        stand.deliver_frames(5);
        stand.finish();
        let file = probe.finish();
        let found = levels(&file);
        assert_eq!(found.len(), 5, "{road:?}");
        for summary in &found {
            let clipped = summary.field("sensor_clipped_cells");
            for row in 0..summary.rows {
                for column in 0..summary.columns {
                    let index = usize::try_from(row * summary.columns + column).expect("зона");
                    let expected = if column < summary.columns / 2 {
                        summary.zone_pixels(column, row)
                    } else {
                        0
                    };
                    assert_eq!(
                        clipped[index], expected,
                        "{road:?}: зона ({column},{row}) — пересвет слева: {}",
                        summary.record
                    );
                }
            }
        }
    }
}

// ---- 3. сводка принадлежит своему кадру ----

#[test]
fn each_levels_summary_describes_the_scene_of_its_own_frame_on_both_roads() {
    const FRAMES: usize = 10;
    for road in LevelsRoad::BOTH {
        let probe = JournalProbe::recording_with_layers("levels-binding", zoom_layer(), 4);
        let Some(mut stand) = SummaryStand::start_configured(
            probe.sink(),
            alternating_scenes(),
            left_then_right,
            Geometry::DEFAULT,
            road.config(),
        ) else {
            return;
        };
        // Всплеск: слоты собираются позже кадров, а не после каждого.
        stand.deliver_burst(FRAMES / 2);
        stand.wake_until_idle();
        stand.deliver_burst(FRAMES / 2);
        stand.finish();
        let file = probe.finish();
        let found = levels(&file);
        assert_eq!(found.len(), FRAMES, "{road:?}: по сводке на кадр");
        for summary in &found {
            let (left, right) = left_and_right(summary, "sensor_clipped_cells");
            let seq = usize::try_from(summary.seq).expect("seq");
            if left_then_right(seq) == 0 {
                assert!(
                    left > 10_000 && right == 0,
                    "{road:?}: кадр {seq} — пересвет слева: {left}/{right}"
                );
            } else {
                assert!(
                    right > 10_000 && left == 0,
                    "{road:?}: кадр {seq} — пересвет справа: {left}/{right}"
                );
            }
        }
    }
}

// ---- 4. картинка не меняется ----

#[test]
fn the_picture_is_bit_identical_with_the_layer_on_and_off_on_both_roads() {
    const FRAMES: usize = 6;
    for road in LevelsRoad::BOTH {
        let mut pictures = Vec::new();
        for layer_on in [false, true] {
            let probe = if layer_on {
                JournalProbe::recording_with_layers("levels-picture-on", zoom_layer(), 8)
            } else {
                JournalProbe::recording("levels-picture-off")
            };
            let Some(mut stand) = SummaryStand::start_configured(
                probe.sink(),
                alternating_scenes(),
                left_then_right,
                Geometry::DEFAULT,
                road.config(),
            ) else {
                return;
            };
            stand.deliver_frames(FRAMES);
            let picture = stand
                .backend
                .read_video_output_image()
                .expect("выход цепочки читается")
                .expect("кадр записан");
            stand.finish();
            let file = probe.finish();
            assert_eq!(
                levels(&file).len(),
                if layer_on { FRAMES } else { 0 },
                "{road:?}, слой {layer_on}: сводки уровней есть ровно когда слой включён"
            );
            pictures.push(picture);
        }
        assert!(
            pictures[0].pixels == pictures[1].pixels,
            "{road:?}: выход цепочки со сводками отличается от выхода без них"
        );
    }
}

// ---- 5. слой выключен: пайплайнов столько же ----

#[test]
fn with_the_layer_off_the_pipeline_count_equals_the_run_without_a_journal_on_both_roads() {
    const FRAMES: usize = 5;
    for road in LevelsRoad::BOTH {
        let counts = |journal: JournalSink| -> Option<(usize, usize)> {
            let mut stand = SummaryStand::start_configured(
                journal,
                vec![Scene::flat(mid_grey())],
                |_| 0,
                Geometry::DEFAULT,
                road.config(),
            )?;
            let at_arm = pipelines_alive(&stand);
            stand.deliver_frames(FRAMES);
            let after_frames = pipelines_alive(&stand);
            stand.finish();
            Some((at_arm, after_frames))
        };
        let Some(without_journal) = counts(JournalSink::disabled()) else {
            return;
        };
        let probe = JournalProbe::recording("levels-layer-off");
        let Some(layer_off) = counts(probe.sink()) else {
            return;
        };
        let file = probe.finish();
        assert!(
            file.of_kind("shader_summary").is_empty(),
            "{road:?}: слой выключен — сводок нет"
        );
        assert_eq!(
            layer_off, without_journal,
            "{road:?}: слой выключен — число пайплайнов (передний проход, хвост, шумодав) то же, что без журнала"
        );
        let probe = JournalProbe::recording_with_layers("levels-layer-on", zoom_layer(), 4);
        let Some(layer_on) = counts(probe.sink()) else {
            return;
        };
        drop(probe.finish());
        assert!(
            layer_on.1 > layer_off.1 && layer_on.0 > layer_off.0,
            "{road:?}: слой включён — близнецы добавили пайплайны: {layer_on:?} против {layer_off:?}"
        );
        println!(
            "pipelines {road:?} (at arm / after frames): no journal {without_journal:?}, layer off {layer_off:?}, layer on {layer_on:?} (+{} / +{})",
            layer_on.0 - layer_off.0,
            layer_on.1 - layer_off.1
        );
    }
}

// ---- 6. сетка, которую проход отвергает: шаг и картинка не страдают ----

#[test]
fn a_grid_too_coarse_for_the_levels_pass_runs_the_step_without_a_summary_and_is_reported_once_on_both_roads() {
    const FRAMES: usize = 4;
    for road in LevelsRoad::BOTH {
        // Сетка 1×1 на 4K: в зоне миллионы ячеек, сумма поля не поместилась бы в 32 бита.
        let probe = JournalProbe::recording_with_layers("levels-too-coarse", zoom_layer(), 1);
        let Some(mut stand) = SummaryStand::start_configured(
            probe.sink(),
            vec![Scene::flat(mid_grey())],
            |_| 0,
            Geometry::UHD_4K,
            road.config(),
        ) else {
            return;
        };
        stand.deliver_frames(FRAMES);
        stand.finish();
        let file = probe.finish();
        let steps = file.of_kind("video_step");
        assert_eq!(steps.len(), FRAMES, "{road:?}: шаги идут");
        assert!(
            steps.iter().all(|step| step["outcome"] == "submitted"),
            "{road:?}: ни один шаг не сорван сводкой"
        );
        assert!(file.events("isp_record_failed").is_empty(), "{road:?}");
        assert!(levels(&file).is_empty(), "{road:?}: сводок уровней нет");
        let events: Vec<_> = file
            .events("shader_summary_unavailable")
            .into_iter()
            .filter(|event| event["stage"] == "front_levels")
            .collect();
        assert_eq!(
            events.len(),
            1,
            "{road:?}: причина названа один раз за взвод: {events:?}"
        );
        assert_eq!(events[0]["reason"], "grid_too_coarse");
    }
}

// ---- 7. шумодав пересоздан посреди взвода ----

#[test]
fn a_denoiser_recreated_mid_arm_gets_its_levels_twins_back_and_no_step_fails() {
    // Сколько кадров после пересоздания сводка может отсутствовать: кадры, записанные на уходящем шумодаве и ещё не
    // собранные, уходят вместе с ним («потеря сводки, а не шага»). Слотов в кольце — три.
    const LOST_AT_MOST: usize = 3;
    const BEFORE: usize = 4;
    const AFTER_EACH: usize = 6;
    let probe = JournalProbe::recording_with_layers("levels-recreated", zoom_layer(), 4);
    let Some(mut stand) = SummaryStand::start_configured(
        probe.sink(),
        vec![Scene::flat(mid_grey())],
        |_| 0,
        Geometry::DEFAULT,
        LevelsRoad::DenoisePack.config(),
    ) else {
        return;
    };
    stand.deliver_frames(BEFORE);
    // Дважды: и первое пересоздание, и повторное после того, как близнецы нового уже построены.
    for _ in 0..2 {
        stand.wake_until_idle();
        stand.backend.retire_viewfinder_denoiser_for_tests();
        stand.deliver_frames(AFTER_EACH);
    }
    stand.finish();
    let file = probe.finish();

    let frames = BEFORE + 2 * AFTER_EACH;
    let steps = file.of_kind("video_step");
    assert_eq!(steps.len(), frames, "шаг на кадр");
    assert!(
        steps.iter().all(|step| step["outcome"] == "submitted"),
        "пересоздание шумодава не сорвало ни одного шага"
    );
    assert!(
        file.events("isp_record_failed").is_empty(),
        "запись ISP не отказывала: {:?}",
        file.events("isp_record_failed")
    );
    let found = levels(&file);
    let seqs: BTreeSet<u64> = found.iter().map(|summary| summary.seq).collect();
    let step_seqs: Vec<u64> = steps
        .iter()
        .map(|step| flight_summary_rig::unsigned(step, "seq"))
        .collect();
    // Без сводки могут остаться только кадры, записанные на уходящем шумодаве и не собранные до его снятия, — хвосты
    // отрезков перед каждым пересозданием. Всё остальное (в том числе все кадры на новых шумодавах) — со сводкой.
    let may_be_lost = |index: usize| {
        let before_retire = |end: usize| (end - LOST_AT_MOST..end).contains(&index);
        before_retire(BEFORE) || before_retire(BEFORE + AFTER_EACH)
    };
    let unexpectedly_missing: Vec<u64> = step_seqs
        .iter()
        .enumerate()
        .filter(|&(index, seq)| !seqs.contains(seq) && !may_be_lost(index))
        .map(|(_, &seq)| seq)
        .collect();
    assert!(
        unexpectedly_missing.is_empty(),
        "кадры после пересоздания шумодава без сводки уровней: {unexpectedly_missing:?} (шаги {step_seqs:?}, со сводкой {seqs:?})"
    );
    let last = *step_seqs.last().expect("шаги есть");
    assert!(
        seqs.contains(&last),
        "последний кадр {last} на новом шумодаве со сводкой"
    );
    assert!(
        found.iter().all(|summary| summary.record["variant"]
            .as_str()
            .is_some_and(|v| v.starts_with("denoise_pack_"))),
        "шумодав остаётся дорогой уровней"
    );
    assert!(
        file.events("shader_summary_unavailable").is_empty(),
        "пересоздание — не отказ сводки: {:?}",
        file.events("shader_summary_unavailable")
    );
}
