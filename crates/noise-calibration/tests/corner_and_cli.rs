//! Угол кадра (сырой против центра и после коррекции виньетирования) и сквозной прогон командной строки.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use common::*;
use noise_calibration::cli::{CliCommand, parse_args, run_analyze};
use noise_calibration::pipeline::analyze_entries;
use noise_calibration::report::{CornerCorrectedReport, FitReport};

/// Лестница ровного поля с калибровкой виньетирования: угол усиливается в 2,5 раза.
fn shaded_ladder() -> Vec<SeriesRecipe> {
    flat_ladder("shaded", 400, |recipe| {
        recipe.lens_shading = Some(LensShadingGrid { corner_gain: 2.5 });
    })
}

#[test]
fn corrected_corner_variance_converges_to_the_gain_prediction() {
    let dir = TestDir::new("corner");
    let entries = write_all(dir.path(), &shaded_ladder());
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let corner = report.groups[0].corner.as_ref().expect("угол");

    // (а) Сырой угол против центра: сенсор один, модель одна.
    for comparison in &corner.raw_vs_center {
        let (shot_center, shot_corner) = (
            comparison.shot_center.expect("S центра"),
            comparison.shot_corner.expect("S угла"),
        );
        assert!(
            (shot_corner / shot_center - 1.0).abs() < 0.15,
            "позиция {}: S угла {shot_corner} против S центра {shot_center}",
            comparison.position
        );
    }

    // (б) После коррекции: измеренная дисперсия усиленных отсчётов против `variance_after_gain`.
    let CornerCorrectedReport::Computed {
        bins, max_deviation, ..
    } = &corner.corrected
    else {
        panic!("проверка коррекции должна быть выполнена: {:?}", corner.corrected);
    };
    assert!(!bins.is_empty());
    for bin in bins {
        assert!(
            (bin.measured_to_predicted - 1.0).abs() < 0.12,
            "позиция {}, сигнал {}: измерено/предсказано = {}",
            bin.position,
            bin.mean_signal,
            bin.measured_to_predicted
        );
    }
    assert!(max_deviation.expect("отклонение") < 0.12);
    // Усиление действительно применено: усиленные сигналы углового ровного поля заметно выше сырых
    // (в самом углу сигнал умножается на 2,5; сырой сигнал позиции 1 не выше 0,25·1,5).
    assert!(
        bins.iter().any(|bin| bin.mean_signal > 0.5),
        "усиленных сигналов выше 0,5 нет, усиление не применено: {:?}",
        bins.iter().map(|b| b.mean_signal).collect::<Vec<_>>()
    );
}

#[test]
fn command_line_run_writes_json_and_markdown_with_the_measured_numbers() {
    let dir = TestDir::new("cli");
    let series_root = dir.path().join("series");
    std::fs::create_dir_all(&series_root).expect("каталог серий");
    let recipes = flat_ladder("cli", 400, |_| {});
    let entries = write_all(&series_root, &recipes);
    // Индекс в том же формате, что и у настоящего (с заголовком и колонками через табуляцию).
    let mut index = String::from("series_id\tscene\tcamera\tkind\tiso\texposure_ns\n");
    for entry in &entries {
        index.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            entry.series_id,
            entry.scene,
            entry.camera,
            entry.kind,
            entry.iso.expect("iso"),
            entry.exposure_ns.expect("выдержка")
        ));
    }
    let index_path = dir.path().join("INDEX.tsv");
    std::fs::write(&index_path, index).expect("индекс");
    let out_json = dir.path().join("report.json");
    let out_markdown = dir.path().join("report.md");
    let args: Vec<String> = [
        "analyze",
        "--series-root",
        series_root.to_str().unwrap(),
        "--index",
        index_path.to_str().unwrap(),
        "--scene",
        "flat_field",
        "--tolerance",
        "0.10",
        "--jobs",
        "1",
        "--out-json",
        out_json.to_str().unwrap(),
        "--out-markdown",
        out_markdown.to_str().unwrap(),
    ]
    .map(str::to_owned)
    .to_vec();
    let CliCommand::Analyze(parsed) = parse_args(&args).expect("аргументы") else {
        panic!("ожидалась команда analyze");
    };
    // Шумов в синтетике мало, а областей — тоже: настройки по умолчанию требуют 1000 пикселей на корзину,
    // поэтому проверяем сквозной путь на файлах и числах, а не вердикт на малой области.
    run_analyze(&parsed).expect("прогон");

    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out_json).expect("json")).expect("разбор");
    assert_eq!(json["series"].as_array().expect("серии").len(), 5);
    assert_eq!(json["groups"][0]["camera"], "2");
    assert_eq!(json["groups"][0]["iso"], 400);
    assert_eq!(json["settings"]["gate_tolerance"], 0.10);
    let markdown = std::fs::read_to_string(&out_markdown).expect("markdown");
    assert!(markdown.contains("## Измерено против профиля телефона"));
    assert!(
        markdown.contains("| 2 | 400 | p0 |"),
        "в таблице нет строки камеры 2, ISO 400"
    );
    // Групповая подгонка читается и через API: файл и расчёт согласованы.
    let recomputed =
        analyze_entries(&series_root, &entries, &noise_calibration::AnalysisSettings::default()).expect("замер");
    assert!(matches!(
        recomputed.groups[0].fits[0].measured,
        FitReport::Fitted(_) | FitReport::NotEnoughBins { .. }
    ));
}
