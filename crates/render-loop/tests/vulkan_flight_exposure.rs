//! Слой `exposure` потока рендера в «чёрном ящике» на настоящем драйвере (RADV, полная validation; flight-recorder 05):
//! плитки статистики автоматики (`ae_tiles`), замеры (`ae_metering`), кадры автоматики (`ae_frame`) и действие
//! `metering_period`, на том же стенде «сцена → статистика → замер → предложение», что у `vulkan_ae_scene`.
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * плитки в журнале по зонам равны эталону CPU (`compute_awb_statistics`) на сцене с известной яркостью по плиткам, а
//!   размер изображения ячеек (`extent`) такой, что каждая ячейка посчитана ровно в одной плитке;
//! * ступенька света сдвигает замеры на ожидаемые EV, а предложение, ушедшее движку, записано на кадре, где оно
//!   опубликовано, и ссылается на замер, который есть в журнале;
//! * тап превращает область кадров и замеров в точку с номером тапа и мерит именно её;
//! * доля кадров со статистикой и число замеров в журнале совпадают с `StatisticsDiagnostics` и счётчиками AE по КАЖДОМУ
//!   исходу, а смена частоты замера пишется действием ровно один раз;
//! * выключенный слой не пишет ни одной своей записи, остальные слои и основа при этом пишутся.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod ae_rig;
mod awb_support;
mod flight_journal_rig;
mod support;
mod vulkan_support;
mod white_engine;

use std::num::NonZeroU32;
use std::sync::Arc;

use ae_rig::cpu_reference::{cpu_reference, varied_layout};
use ae_rig::{
    AeRig, DARK_START_PRODUCT, FIRST_TS, FRAME_NANOS, RigSetup, RigStream, SCENE_SCALE, SceneLayout, TILE_COUNT,
    manual_lamp_white, rig_journaled,
};
use camera_contract::three_a::{MeteringRegion, PointRequestId, SensorPoint};
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalLayer, LayerSet};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::AutoExposureConfig;
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderCommandOutcome};
use serde_json::Value;
use support::Journal;

const EXPOSURE_AND_WHITE: [JournalLayer; 2] = [JournalLayer::Exposure, JournalLayer::White];

fn layers(of: &[JournalLayer]) -> LayerSet {
    of.iter().fold(LayerSet::empty(), |set, layer| set.with(*layer))
}

/// Замер на каждом кадре: журнал и расписание сверяются кадр в кадр.
fn every_frame() -> AutoExposureConfig {
    AutoExposureConfig {
        statistics_every_n_frames: 1,
        ..AutoExposureConfig::default()
    }
}

/// Стенд с журналом (слои `of`) и сценой `layout`. `None` — GPU пропущен.
fn journaled(
    label: &str,
    of: &[JournalLayer],
    config: AutoExposureConfig,
    layout: SceneLayout,
) -> Option<(AeRig, Arc<Journal>, JournalProbe)> {
    let probe = JournalProbe::recording_with_layers(label, layers(of), 8);
    let (rig, journal) = rig_journaled(
        RigSetup {
            auto_exposure: Some(config),
            white_balance: Some(manual_lamp_white()),
            scene: "checker_bb2800",
            start_product: DARK_START_PRODUCT,
            scene_scale: SCENE_SCALE,
            allow_clipping: false,
            layout,
            stream: RigStream::Reference,
        },
        probe.sink(),
    )?;
    Some((rig, journal, probe))
}

/// Номер кадра стенда по метке сенсора записи.
fn frame_of(record: &Value) -> i64 {
    (JournalFile::int(record, "sensor_ns") - FIRST_TS) / FRAME_NANOS
}

fn number(record: &Value, pointer: &str) -> f64 {
    record
        .pointer(pointer)
        .and_then(Value::as_f64)
        .unwrap_or_else(|| panic!("нет числа {pointer} в {record}"))
}

fn zone_words(record: &Value, field: &str) -> Vec<u64> {
    record["zones"][field]
        .as_array()
        .unwrap_or_else(|| panic!("нет поля {field} в {record}"))
        .iter()
        .map(|value| value.as_u64().expect("число зоны"))
        .collect()
}

/// Левая половина кадра светлая, правая тёмная на 2 EV.
fn left_bright_layout() -> SceneLayout {
    SceneLayout::PerTile(
        (0..TILE_COUNT)
            .map(|index| if index % 32 < 16 { 1.0 } else { 0.25 })
            .collect(),
    )
}

#[test]
fn ae_tiles_in_the_journal_equal_the_cpu_reference_zone_by_zone() {
    let Some((mut rig, journal, probe)) =
        journaled("ae-tiles", &[JournalLayer::Exposure], every_frame(), varied_layout())
    else {
        return;
    };
    let mut expected = Vec::new();
    for _ in 0..20 {
        // Плитки кадра зависят от экспозиции, стоявшей на нём (её меняет AE): эталон строится по тем же числам стенда.
        let shot = rig.step();
        expected.push(cpu_reference(&rig.scene_tiles(shot.sensor_product)));
    }
    rig.finish(&journal);
    let file = probe.finish();
    assert_eq!(file.records_lost, 0);
    let summaries: Vec<&Value> = file
        .of_kind("shader_summary")
        .into_iter()
        .filter(|record| record["stage"] == "ae_tiles")
        .collect();
    assert!(
        summaries.len() >= 15,
        "плитки есть почти на каждом кадре: {}",
        summaries.len()
    );
    for record in summaries {
        assert_eq!(record["grid"], serde_json::json!([32, 24]), "сетка автоматики как есть");
        assert_eq!(
            record["extent"],
            serde_json::json!([32, 24]),
            "ячеек 2×2 в кадре стенда: 32×24"
        );
        assert_eq!(record["group"], serde_json::json!([1, 1]));
        assert_eq!(record["unit"], "cell");
        let frame = usize::try_from(frame_of(record)).expect("кадр");
        let reference = &expected[frame];
        let (sum_r, sum_g, sum_b) = (
            zone_words(record, "sum_r"),
            zone_words(record, "sum_g"),
            zone_words(record, "sum_b"),
        );
        let (used, saturated) = (zone_words(record, "used_cells"), zone_words(record, "saturated_cells"));
        for (zone, tile) in reference.tiles().iter().enumerate() {
            // Деление уровня на видеокарте не точное: сумма плитки может разойтись на один шаг квантования.
            for (journaled, expected) in [
                (sum_r[zone], tile.sum_r),
                (sum_g[zone], tile.sum_g),
                (sum_b[zone], tile.sum_b),
            ] {
                assert!(
                    journaled.abs_diff(u64::from(expected)) <= 1,
                    "кадр {frame}, зона {zone}: в журнале {journaled}, эталон {expected}"
                );
            }
            assert_eq!(used[zone], u64::from(tile.used_cells), "кадр {frame}, зона {zone}");
            assert_eq!(
                saturated[zone],
                u64::from(tile.saturated_cells),
                "кадр {frame}, зона {zone}"
            );
        }
        // Размер изображения ячеек верен: каждая ячейка посчитана в одной плитке (ни одной потерянной и лишней).
        let counted: u64 = used
            .iter()
            .zip(&saturated)
            .map(|(used, saturated)| used + saturated)
            .sum();
        assert_eq!(
            counted,
            32 * 24,
            "кадр {frame}: ячеек в плитках столько, сколько в extent"
        );
    }
}

#[test]
fn a_light_step_shifts_the_journaled_measurements_by_the_expected_ev_and_the_proposal_is_written_on_its_frame() {
    let Some((mut rig, journal, probe)) =
        journaled("ae-step", &EXPOSURE_AND_WHITE, every_frame(), SceneLayout::Uniform)
    else {
        return;
    };
    let mut light_by_frame = Vec::new();
    for _ in 0..30 {
        light_by_frame.push(rig.light);
        rig.step();
    }
    let step_frame = light_by_frame.len();
    rig.light *= 4.0; // два EV светлее
    for _ in 0..50 {
        light_by_frame.push(rig.light);
        rig.step();
    }
    let published = rig
        .viewfinder()
        .auto_exposure
        .expect("AE включён")
        .counters
        .proposals_published;
    let products: Vec<f64> = rig.history.iter().map(|shot| shot.sensor_product).collect();
    rig.finish(&journal);
    let file = probe.finish();

    let accepted: Vec<&Value> = file
        .of_kind("ae_metering")
        .into_iter()
        .filter(|record| record["verdict"] == "accepted")
        .collect();
    let at = |frame: usize| {
        *accepted
            .iter()
            .find(|record| frame_of(record) == i64::try_from(frame).expect("кадр"))
            .unwrap_or_else(|| panic!("замера кадра {frame} нет"))
    };
    let (before, after) = (at(step_frame - 2), at(step_frame + 6));
    // Яркость кадра в журнале сдвигается ровно так, как сдвинулись свет и выдержка кадра (стенд знает оба).
    let frame_level = |frame: usize| (light_by_frame[frame] * products[frame]).log2();
    let (b, a) = (frame_of(before) as usize, frame_of(after) as usize);
    let shift =
        number(after, "/measurement/scene_log2_luminance") - number(before, "/measurement/scene_log2_luminance");
    assert!(
        (shift - (frame_level(a) - frame_level(b))).abs() < 0.15,
        "яркость кадров {b}→{a} сдвинулась на {shift} EV, стенд ждёт {}",
        frame_level(a) - frame_level(b)
    );
    // «Сколько света нужно сцене» не зависит от выдержки кадра: светлее на 2 EV — нужно на 2 EV меньше.
    let required_shift =
        number(after, "/measurement/required_log2_s_iso") - number(before, "/measurement/required_log2_s_iso");
    assert!(
        (required_shift + 2.0).abs() < 0.2,
        "нужное произведение изменилось на {required_shift} EV, ждём -2"
    );

    // Предложения: в записи кадра ровно там, где счётчик опубликованных вырос, и каждое ссылается на замер из журнала.
    let frames = file.of_kind("ae_frame");
    let proposals: Vec<&Value> = frames
        .iter()
        .copied()
        .filter(|record| record.get("proposal").is_some())
        .collect();
    assert_eq!(
        proposals.len() as u64,
        published,
        "{} записей против счётчика {published}",
        proposals.len()
    );
    for record in &proposals {
        let measured = record["proposal"]["measured_sensor_ns"]
            .as_i64()
            .expect("метка измеренного кадра");
        assert!(
            accepted
                .iter()
                .any(|metering| metering["sensor_ns"].as_i64() == Some(measured)),
            "предложение ссылается на кадр {measured}, замера которого нет в журнале"
        );
    }
    let target = |record: &&Value| number(record, "/proposal/target_log2_s_iso");
    let early = proposals
        .iter()
        .rfind(|record| frame_of(record) < step_frame as i64)
        .expect("предложение до ступеньки");
    let late = proposals.last().expect("предложение после ступеньки");
    assert!(
        (target(late) - target(early) + 2.0).abs() < 0.3,
        "цель предложений сдвинулась на {} EV, ждём -2",
        target(late) - target(early)
    );
}

#[test]
fn a_tap_turns_the_area_of_the_frames_and_of_the_measurements_into_the_tap_point() {
    let Some((mut rig, journal, probe)) =
        journaled("ae-tap", &[JournalLayer::Exposure], every_frame(), left_bright_layout())
    else {
        return;
    };
    rig.run(30);
    let tap_frame = rig.frame;
    let region = MeteringRegion::new(SensorPoint::new(0.8, 0.5).expect("точка"), 0.1).expect("регион");
    rig.tap(region, PointRequestId(5));
    rig.run(40);
    rig.finish(&journal);
    let file = probe.finish();

    for record in file.of_kind("ae_frame") {
        let frame = frame_of(record);
        if frame < tap_frame {
            assert_eq!(record["area"]["kind"], "whole_frame", "до тапа весь кадр: кадр {frame}");
        } else {
            // Указание движка рендер применяет на первом же кадре после публикации.
            assert_eq!(record["area"]["kind"], "point", "кадр {frame}");
            assert_eq!(record["area"]["request"], 5);
            let rect = record["area"]["rect"].as_array().expect("прямоугольник точки");
            let center_x = rect[0].as_f64().expect("x") + rect[2].as_f64().expect("w") / 2.0;
            assert!((center_x - 0.8).abs() < 0.02, "центр области — тап: {rect:?}");
        }
    }
    let accepted: Vec<&Value> = file
        .of_kind("ae_metering")
        .into_iter()
        .filter(|record| record["verdict"] == "accepted")
        .collect();
    let last_whole = accepted
        .iter()
        .rfind(|record| record["area"]["kind"] == "whole_frame")
        .expect("замер всего кадра");
    let last_point = accepted
        .iter()
        .rfind(|record| record["area"]["kind"] == "point")
        .expect("замер точки");
    assert_eq!(last_point["area"]["request"], 5, "замер мерил область с номером тапа");
    assert!(
        frame_of(last_point) > frame_of(last_whole),
        "точечные замеры идут после тапа"
    );
    // Правая половина темнее на 2 EV: точке нужно света заметно больше, чем кадру целиком (среднее 1 и 0,25 — 1,3 EV).
    let difference =
        number(last_point, "/measurement/required_log2_s_iso") - number(last_whole, "/measurement/required_log2_s_iso");
    assert!(
        (difference - 1.32).abs() < 0.4,
        "точка тёмной половины требует на {difference} EV больше"
    );
}

fn set_period(rig: &mut AeRig, frames: u32) -> ViewfinderCommandOutcome {
    rig.backend
        .apply_viewfinder_command(ViewfinderCommand::SetStatisticsPeriod(
            NonZeroU32::new(frames).expect("период не нулевой"),
        ))
}

#[test]
fn the_journal_agrees_with_the_schedule_and_with_every_ae_counter_and_a_period_change_is_one_action() {
    let Some((mut rig, journal, probe)) = journaled(
        "ae-reconcile",
        &[JournalLayer::Exposure],
        AutoExposureConfig::default(),
        varied_layout(),
    ) else {
        return;
    };
    rig.run(60); // период 4 из конфига, холодный старт закончился
    assert_eq!(set_period(&mut rig, 1), ViewfinderCommandOutcome::Applied);
    assert_eq!(set_period(&mut rig, 1), ViewfinderCommandOutcome::AlreadyInEffect);
    rig.run(20);
    // Кадры без спаренного результата (при периоде 1 статистика на них считается): замера нет, причина названа.
    for _ in 0..3 {
        rig.step_with(false);
    }
    rig.run(10);
    assert_eq!(set_period(&mut rig, 15), ViewfinderCommandOutcome::Applied);
    rig.run(60);
    let viewfinder = rig.viewfinder();
    let schedule = viewfinder.statistics.expect("у AE есть расписание");
    let counters = viewfinder.auto_exposure.expect("AE включён").counters;
    rig.finish(&journal);
    let file = probe.finish();

    // Расписание: каждый кадр обработки — одна запись, а доля посчитанных совпадает с диагностикой расписания.
    let frames = file.of_kind("ae_frame");
    let computed = frames
        .iter()
        .filter(|record| record["stats"]["verdict"] == "computed")
        .count() as u64;
    let skipped = frames
        .iter()
        .filter(|record| record["stats"]["verdict"] == "skipped_by_period")
        .count() as u64;
    assert_eq!(
        (computed, skipped),
        (schedule.requested, schedule.skipped_by_period),
        "{schedule:?}"
    );
    let periods: Vec<u64> = frames
        .iter()
        .map(|record| record["stats"]["period"].as_u64().expect("период"))
        .collect();
    assert_eq!(periods.first(), Some(&4));
    assert_eq!(
        periods.last(),
        Some(&15),
        "запись несёт период, с которым принято решение кадра"
    );
    let in_period_one: Vec<&&Value> = frames.iter().filter(|record| record["stats"]["period"] == 1).collect();
    assert!(
        in_period_one.len() >= 25
            && in_period_one
                .iter()
                .all(|record| record["stats"]["verdict"] == "computed"),
        "при периоде 1 статистика на каждом кадре"
    );
    assert!(
        frames
            .iter()
            .filter(|record| record["stats"]["verdict"] == "computed")
            .any(|record| record["stats"]["reason"] == "periodic"),
        "обычные замеры по ритму названы periodic"
    );
    assert_eq!(frames[0]["stats"]["reason"], "stream_start", "первый кадр потока");

    // Замеры: по каждому из одиннадцати исходов записей ровно столько, сколько насчитал AE (E21).
    let metering = file.of_kind("ae_metering");
    let count = |verdict: &str| metering.iter().filter(|record| record["verdict"] == verdict).count() as u64;
    for (verdict, counted) in [
        ("accepted", counters.accepted),
        ("failed", counters.failed),
        ("rejected_foreign_area", counters.rejected_foreign_area),
        ("rejected_stale", counters.rejected_stale),
        ("ignored_manual", counters.ignored_manual),
        ("ignored_holding", counters.ignored_holding),
        ("skipped_no_paired_exposure", counters.skipped_no_paired_exposure),
        ("skipped_no_exposure_stamp", counters.skipped_no_exposure_stamp),
        ("skipped_meter_busy", counters.skipped_meter_busy),
        ("skipped_area_unavailable", counters.skipped_area_unavailable),
        ("statistics_stale", counters.statistics_stale),
    ] {
        assert_eq!(count(verdict), counted, "{verdict}: журнал и счётчик AE разошлись");
    }
    assert!(
        counters.accepted > 20 && counters.skipped_no_paired_exposure >= 3,
        "{counters:?}"
    );

    // Смена частоты — действие основы: две реальные смены, повтор того же значения ничего не пишет.
    let actions: Vec<u64> = file
        .actions("metering_period")
        .iter()
        .map(|record| record["frames"].as_u64().expect("кадры"))
        .collect();
    assert_eq!(actions, [1, 15]);
}

#[test]
fn a_disabled_layer_writes_none_of_its_records_while_the_other_layers_and_the_base_keep_writing() {
    let mut observed = Vec::new();
    for (label, enabled) in [
        ("layers-none", Vec::new()),
        ("layers-exposure", vec![JournalLayer::Exposure]),
        ("layers-white", vec![JournalLayer::White]),
    ] {
        let Some((mut rig, journal, probe)) = journaled(label, &enabled, every_frame(), varied_layout()) else {
            return;
        };
        rig.run(12);
        assert_eq!(set_period(&mut rig, 3), ViewfinderCommandOutcome::Applied);
        rig.run(6);
        rig.finish(&journal);
        let file = probe.finish();
        let tiles = file
            .of_kind("shader_summary")
            .into_iter()
            .filter(|record| record["stage"] == "ae_tiles")
            .count();
        observed.push((
            enabled.clone(),
            file.of_kind("ae_frame").len(),
            file.of_kind("ae_metering").len(),
            tiles,
            file.of_kind("white_frame").len(),
            file.actions("metering_period").len(),
            file.records_lost,
        ));
    }
    let [none, exposure, white] = [&observed[0], &observed[1], &observed[2]];
    // (слои, ae_frame, ae_metering, ae_tiles, white_frame, действие, потери)
    assert_eq!(
        (none.1, none.2, none.3, none.4),
        (0, 0, 0, 0),
        "без слоёв нет ни одной записи слоёв"
    );
    assert!(
        exposure.1 >= 15 && exposure.2 >= 10 && exposure.3 >= 10,
        "слой exposure пишет: {exposure:?}"
    );
    assert_eq!(exposure.4, 0, "слой white выключен: white_frame нет");
    assert_eq!(
        (white.1, white.2, white.3),
        (0, 0, 0),
        "слой exposure выключен: ни одной его записи"
    );
    assert!(white.4 >= 15, "слой white пишет: {white:?}");
    for run in &observed {
        assert_eq!(run.5, 1, "действие основы пишется при любом наборе слоёв: {run:?}");
        assert_eq!(run.6, 0, "потерь записей нет: {run:?}");
    }
}
