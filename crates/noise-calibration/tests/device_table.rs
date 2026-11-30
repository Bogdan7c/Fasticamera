//! Таблица шума устройства: запись по замеру, чтение обратно, ворота «таблица против замера»,
//! сравнение холод/жара.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::sync::Arc;

use camera_contract::ids::CameraId;
use common::*;
use noise_calibration::pipeline::{analyze_entries, analyze_entries_against};
use noise_calibration::report::{GateOutcome, GateVerdict, ReferenceModelKind, TableExclusion};
use noise_calibration::table_export::{device_identity, write_table_file};
use noise_model::{CameraNoiseCurve, ChannelNoise, DeviceNoiseTable, IsoPoint, NoiseModelSource, TableProvenance};

fn two_iso_ladders() -> Vec<SeriesRecipe> {
    let mut recipes = flat_ladder("a400", 400, |_| {});
    recipes.extend(flat_ladder("a800", 800, |recipe| recipe.seed += 50));
    recipes
}

/// Таблица из заданных точек одной камеры «2» для устройства синтетических серий.
fn table_with(points: Vec<(u32, [(f64, f64); 4])>) -> DeviceNoiseTable {
    let points = points
        .into_iter()
        .map(|(iso, channels)| IsoPoint {
            iso,
            channels: channels.map(|(shot, read)| ChannelNoise { shot, read }),
        })
        .collect();
    DeviceNoiseTable::new(
        device_identity("TestMaker T-1000").unwrap(),
        TableProvenance {
            tool: "test".to_owned(),
            session: "test".to_owned(),
            measured_on: "2026-11-30".to_owned(),
            series: vec!["s".to_owned()],
            gate_tolerance: 0.1,
        },
        vec![CameraNoiseCurve::new(CameraId::new("2").unwrap(), points).unwrap()],
    )
    .unwrap()
}

#[test]
fn written_table_holds_the_measured_curve_reads_back_and_lists_skipped_groups() {
    let dir = TestDir::new("table-write");
    let mut recipes = two_iso_ladders();
    // Камера 3 снята только закрытым объективом: яркой кривой нет — в таблицу не идёт.
    let mut dark_only = SeriesRecipe::closed_lens("cam3_dark", 400, 9);
    dark_only.camera = "3";
    recipes.push(dark_only);
    let entries = write_all(dir.path(), &recipes);
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let path = dir.path().join("out/noise-profile.json");
    let file = write_table_file(&report, &path, "denoise 03").expect("запись таблицы");

    assert!(file.readback_verified);
    assert_eq!(file.written.len(), 2);
    assert!(
        file.skipped
            .iter()
            .any(|s| s.group.camera == "3" && s.reason != TableExclusion::NoSeries),
        "{:?}",
        file.skipped
    );
    // Файл читается форматом `noise-model` и хранит измеренные коэффициенты (в допуске подгонки).
    let table = DeviceNoiseTable::parse(
        &std::fs::read_to_string(&path).unwrap(),
        &device_identity("TestMaker T-1000").unwrap(),
    )
    .expect("разбор");
    let curve = &table.cameras()[0];
    assert_eq!(curve.camera(), &CameraId::new("2").unwrap());
    assert_eq!(curve.points().iter().map(|p| p.iso).collect::<Vec<_>>(), [400, 800]);
    for point in curve.points() {
        for (position, channel) in point.channels.iter().enumerate() {
            let (shot, _) = TRUE_NOISE[position];
            assert!(
                (channel.shot / shot - 1.0).abs() < 0.12,
                "ISO {} поз. {position}: S {}",
                point.iso,
                channel.shot
            );
        }
    }
    assert_eq!(table.provenance().series.len(), 10);
    assert_eq!(table.provenance().session, "denoise 03");
    assert!((table.provenance().gate_tolerance - 0.10).abs() < 1e-12);
    assert_eq!(table.device().model, "T-1000");
}

#[test]
fn series_from_different_devices_refuse_to_make_a_table() {
    let dir = TestDir::new("table-device");
    let mut recipes = flat_ladder("one", 400, |_| {});
    recipes.extend(flat_ladder("two", 800, |recipe| recipe.device = "Other Phone-2"));
    let entries = write_all(dir.path(), &recipes);
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let error = write_table_file(&report, &dir.path().join("t.json"), "denoise 03").expect_err("устройства разные");
    assert!(error.to_string().contains("разных устройствах"), "{error}");
    assert!(!dir.path().join("t.json").exists());
}

fn gate_against(table: DeviceNoiseTable, recipes: &[SeriesRecipe], label: &str) -> noise_calibration::Report {
    let dir = TestDir::new(label);
    let entries = write_all(dir.path(), recipes);
    let source = NoiseModelSource::DeviceTable(Arc::new(table));
    analyze_entries_against(
        dir.path(),
        &entries,
        &small_region_settings(),
        &source,
        ReferenceModelKind::DeviceTable {
            path: "t.json".to_owned(),
            measured_on: "2026-11-30".to_owned(),
        },
    )
    .expect("замер")
}

#[test]
fn table_gate_passes_for_the_true_table_fails_on_the_spoiled_channel_and_reports_missing_iso() {
    // Профиль телефона в кадрах специально отсутствует: ворота идут только по таблице.
    let ladder = |iso: u32| flat_ladder("g", iso, |recipe| recipe.profile = ProfileInFrames::Absent);
    // Верная таблица (точка ISO 400 с заложенным шумом, ISO 800 — те же коэффициенты).
    let truth = TRUE_NOISE;
    let report = gate_against(table_with(vec![(400, truth), (800, truth)]), &ladder(400), "tg-pass");
    assert_eq!(report.gate_verdict, GateVerdict::Pass, "{:?}", report.groups[0].gate);

    // Позиция 2: S ×1,4 — провал ровно там.
    let mut spoiled = truth;
    spoiled[2].0 *= 1.4;
    let report = gate_against(
        table_with(vec![(400, spoiled), (800, spoiled)]),
        &ladder(400),
        "tg-fail",
    );
    let gate = &report.groups[0].gate;
    assert!(matches!(gate[2].outcome, GateOutcome::Fail { .. }), "{:?}", gate[2]);
    assert!(matches!(gate[0].outcome, GateOutcome::Pass { .. }), "{:?}", gate[0]);

    // ISO серии (1600) вне диапазона таблицы 400…800: различимый исход, а не молчаливое зажатие.
    let report = gate_against(table_with(vec![(400, truth), (800, truth)]), &ladder(1600), "tg-range");
    assert!(
        report.groups[0]
            .gate
            .iter()
            .all(|g| matches!(&g.outcome, GateOutcome::ModelUnavailable { reason } if reason.contains("400"))),
        "{:?}",
        report.groups[0].gate
    );
    assert_eq!(report.groups[0].verdict, GateVerdict::Incomplete);
}

#[test]
fn hot_series_are_compared_with_cool_ones_but_stay_out_of_groups() {
    let mut cool = SeriesRecipe::closed_lens("cool", 1600, 31);
    cool.truth = [(1.0e-3, 4.35e-6); 4];
    let mut hot = cool.clone();
    hot.series_id = "hot".to_owned();
    hot.scene = "lens_covered_hot";
    hot.seed = 32;
    // На жаре 2 % пикселей подогреты на 10 DN.
    hot.dark.hot_pixels = (0..BUFFER_SIZE)
        .flat_map(|y| (0..BUFFER_SIZE).map(move |x| (x, y)))
        .filter(|(x, y)| (x * 7 + y * 13) % 50 == 0)
        .collect();
    hot.dark.hot_offset_dn = 10.0;
    let dir = TestDir::new("hot-cool");
    let entries = write_all(dir.path(), &[cool, hot]);
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    // Горячая серия не пошла в группы (модель шума — по холодным).
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].series_ids, vec!["cool".to_owned()]);
    // Сравнение есть, и на жаре подогретых пикселей выше +5 DN намного больше, чем на холоде.
    let comparison = report
        .hot_vs_cool
        .iter()
        .find(|c| c.region == "center")
        .expect("сравнение");
    assert_eq!(comparison.hot_series, "hot");
    assert_eq!(comparison.cool_series, "cool");
    let (hot_count, cool_count) = (
        comparison.hot.above_5_dn_per_megapixel.expect("жара"),
        comparison.cool.above_5_dn_per_megapixel.expect("холод"),
    );
    assert!(
        hot_count > 10_000.0 && cool_count < 1_000.0,
        "жара {hot_count}, холод {cool_count}"
    );
    assert!(comparison.hot.tail_fraction > 0.01 && comparison.cool.tail_fraction < 0.002);
}

#[test]
fn hot_series_with_a_whole_frame_region_find_their_cool_twin_by_region_name() {
    // «Вырезки» и «весь кадр» снимаются отдельными сериями: пара — по имени области, а не по первой серии камеры.
    let dir = TestDir::new("hot-cool-names");
    let cool_crops = SeriesRecipe::closed_lens("cool_crops", 1600, 41);
    let mut hot_crops = SeriesRecipe::closed_lens("hot_crops", 1600, 42);
    hot_crops.scene = "lens_covered_hot";
    let entries = write_all(dir.path(), &[cool_crops, hot_crops]);
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let names: Vec<_> = report
        .hot_vs_cool
        .iter()
        .map(|c| (c.region.as_str(), c.cool_series.as_str()))
        .collect();
    assert_eq!(names, vec![("center", "cool_crops"), ("corner_top_left", "cool_crops")]);
}

#[test]
fn corner_prediction_follows_the_reference_model_not_the_profile_in_frames() {
    // В кадрах профиля нет вовсе, ворота идут по таблице: угол обязан предсказываться по таблице (раньше без профиля
    // угол пропускался). Усиление углу даёт калибровка виньетирования.
    let shaded = |label: &str, table: DeviceNoiseTable| {
        let recipes = flat_ladder("shade", 400, |recipe| {
            recipe.profile = ProfileInFrames::Absent;
            recipe.lens_shading = Some(LensShadingGrid { corner_gain: 2.5 });
        });
        gate_against(table, &recipes, label)
    };
    let truth = TRUE_NOISE;
    let report = shaded("corner-true", table_with(vec![(400, truth), (800, truth)]));
    let corner = report.groups[0].corner.as_ref().expect("угол");
    assert!(matches!(
        corner.prediction_model,
        ReferenceModelKind::DeviceTable { .. }
    ));
    let noise_calibration::report::CornerCorrectedReport::Computed { bins, .. } = &corner.corrected else {
        panic!("угол по таблице должен считаться: {:?}", corner.corrected);
    };
    assert!(bins.iter().all(|bin| (bin.measured_to_predicted - 1.0).abs() < 0.12));

    // Таблица с S ×1,5: предсказание по ней выше измеренного (отношение около 1/1,5 на ярких корзинах) — угол
    // действительно берёт модель таблицы, а не заложенную в кадрах.
    let mut inflated = truth;
    for channel in &mut inflated {
        channel.0 *= 1.5;
    }
    let report = shaded("corner-inflated", table_with(vec![(400, inflated), (800, inflated)]));
    let noise_calibration::report::CornerCorrectedReport::Computed { bins, .. } =
        &report.groups[0].corner.as_ref().expect("угол").corrected
    else {
        panic!("угол должен считаться");
    };
    assert!(
        bins.iter().any(|bin| bin.measured_to_predicted < 0.8),
        "{:?}",
        bins.iter().map(|b| b.measured_to_predicted).collect::<Vec<_>>()
    );
}

#[test]
fn table_channels_follow_fit_positions_not_list_order_and_broken_reports_are_refused() {
    let dir = TestDir::new("table-order");
    let entries = write_all(dir.path(), &flat_ladder("o", 400, |_| {}));
    let mut report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let straight = noise_calibration::table_export::build_table(&report, "s")
        .expect("таблица")
        .0;
    // Порядок подгонок в отчёте не должен влиять на каналы таблицы: канал определяет `fit.position`.
    report.groups[0].fits.reverse();
    let reversed = noise_calibration::table_export::build_table(&report, "s")
        .expect("таблица")
        .0;
    assert_eq!(straight, reversed);
    // Не 4 позиции — явная ошибка, а не усечение по `zip`.
    report.groups[0].fits.pop();
    let error = noise_calibration::table_export::build_table(&report, "s").expect_err("три позиции");
    assert!(error.to_string().contains("подгонок 3"), "{error}");
    // Повтор позиции — тоже ошибка.
    report.groups[0].fits = vec![report.groups[0].fits[0].clone(); 4];
    let error = noise_calibration::table_export::build_table(&report, "s").expect_err("повтор");
    assert!(error.to_string().contains("повторяется"), "{error}");
}

#[test]
fn session_name_goes_into_the_table_provenance() {
    let dir = TestDir::new("table-session");
    let entries = write_all(dir.path(), &flat_ladder("s", 400, |_| {}));
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let path = dir.path().join("t.json");
    write_table_file(&report, &path, "denoise 07").expect("запись");
    let device = device_identity("TestMaker T-1000").unwrap();
    let table = DeviceNoiseTable::parse(&std::fs::read_to_string(&path).unwrap(), &device).unwrap();
    assert_eq!(table.provenance().session, "denoise 07");
}

#[test]
fn table_gate_refuses_series_from_different_devices_like_table_writing_does() {
    let dir = TestDir::new("table-gate-device");
    let series_root = dir.path().join("series");
    std::fs::create_dir_all(&series_root).unwrap();
    let mut recipes = flat_ladder("one", 400, |_| {});
    recipes.extend(flat_ladder("two", 800, |recipe| recipe.device = "Other Phone-2"));
    let entries = write_all(&series_root, &recipes);
    let table_path = dir.path().join("table.json");
    std::fs::write(
        &table_path,
        table_with(vec![(400, TRUE_NOISE), (800, TRUE_NOISE)])
            .to_json()
            .unwrap(),
    )
    .unwrap();
    let mut index = String::from("series_id\tscene\tcamera\tkind\tiso\texposure_ns\n");
    for entry in &entries {
        index.push_str(&format!(
            "{}\t{}\t{}\tk\t{}\t1\n",
            entry.series_id,
            entry.scene,
            entry.camera,
            entry.iso.unwrap()
        ));
    }
    let index_path = dir.path().join("INDEX.tsv");
    std::fs::write(&index_path, index).unwrap();
    let args: Vec<String> = [
        "analyze",
        "--series-root",
        series_root.to_str().unwrap(),
        "--index",
        index_path.to_str().unwrap(),
        "--gate-source",
        "table",
        "--table",
        table_path.to_str().unwrap(),
        "--jobs",
        "1",
        "--out-json",
        dir.path().join("o.json").to_str().unwrap(),
        "--out-markdown",
        dir.path().join("o.md").to_str().unwrap(),
    ]
    .map(str::to_owned)
    .to_vec();
    let noise_calibration::cli::CliCommand::Analyze(parsed) = noise_calibration::cli::parse_args(&args).unwrap() else {
        panic!("ожидалась команда analyze");
    };
    let error = noise_calibration::cli::run_analyze(&parsed).expect_err("разные устройства");
    assert!(error.to_string().contains("разных устройствах"), "{error}");
}

#[test]
fn hot_comparison_skips_cool_candidates_without_dark_numbers_before_choosing_the_first() {
    let dir = TestDir::new("hot-cool-filter");
    let cool = SeriesRecipe::closed_lens("b_cool", 1600, 51);
    let mut hot = SeriesRecipe::closed_lens("hot", 1600, 52);
    hot.scene = "lens_covered_hot";
    let entries = write_all(dir.path(), &[cool, hot]);
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    // Подсовываем «более раннюю по номеру» холодную серию без тёмных показателей: выбор должен её пропустить.
    let mut series = report.series.clone();
    let mut broken = series.iter().find(|s| s.series_id == "b_cool").unwrap().clone();
    broken.series_id = "a_broken".to_owned();
    for region in &mut broken.regions {
        region.dark = None;
    }
    series.push(broken);
    let comparisons = noise_calibration::hot_cool::compare_hot_and_cool(&series);
    assert_eq!(comparisons.len(), 2);
    assert!(
        comparisons.iter().all(|c| c.cool_series == "b_cool"),
        "{:?}",
        comparisons.iter().map(|c| &c.cool_series).collect::<Vec<_>>()
    );
}
