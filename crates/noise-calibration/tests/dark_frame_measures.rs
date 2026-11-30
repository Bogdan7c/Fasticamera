//! Закрытый объектив: горячие и «застрявшие» пиксели, сдвиг чёрного, неподвижный узор и полосы;
//! чистый шум ложных находок не даёт.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use common::*;
use noise_calibration::pipeline::analyze_entries;
use noise_calibration::report::{Phenomenon, RegionReport, Report};

fn analyze(recipes: &[SeriesRecipe], label: &str) -> Report {
    let dir = TestDir::new(label);
    let entries = write_all(dir.path(), recipes);
    analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер")
}

fn center_of<'a>(report: &'a Report, series_id: &str) -> &'a RegionReport {
    report
        .series
        .iter()
        .find(|s| s.series_id == series_id)
        .and_then(|s| s.regions.iter().find(|r| r.name == "center"))
        .expect("центр серии")
}

/// Закрытый объектив с заметным шумом (ISO 1600: σ около 2 DN у O из `TRUE_NOISE`·масштаб).
fn noisy_dark(series_id: &str, seed: u64) -> SeriesRecipe {
    let mut recipe = SeriesRecipe::closed_lens(series_id, 1600, seed);
    // σ чтения ≈ 2 DN: O = (2/959)² ≈ 4,35e-6 в каждом канале.
    recipe.truth = [(1.0e-3, 4.35e-6); 4];
    recipe.profile = ProfileInFrames::Given(recipe.truth);
    recipe
}

#[test]
fn planted_defects_are_found_and_clean_noise_gives_no_false_ones() {
    // Горячие: 7 в центре (координаты буфера 32..96, вне пересечения с углом 0..64) и 3 в углу; застрявших 2.
    let hot_centre = [(70, 40), (66, 55), (60, 70), (73, 81), (80, 44), (90, 90), (51, 80)];
    let hot_corner = [(5, 5), (20, 33), (50, 10)];
    let mut defective = noisy_dark("defects", 1);
    defective.dark.hot_pixels = hot_centre.iter().chain(&hot_corner).copied().collect();
    defective.dark.hot_offset_dn = 30.0;
    defective.dark.stuck_pixels = vec![(44, 60, 66), (86, 36, 63)];
    let clean = noisy_dark("clean", 2);
    let report = analyze(&[defective, clean], "dark-defects");

    let found = center_of(&report, "defects").dark.as_ref().expect("тёмный отчёт");
    assert_eq!(found.defects.hot_pixels, 7, "{:?}", found.defects);
    assert_eq!(found.defects.stuck_pixels, 2, "{:?}", found.defects);
    let megapixels = f64::from(REGION_SIZE * REGION_SIZE) / 1e6;
    assert!((found.defects.hot_per_megapixel - 7.0 / megapixels).abs() < 1e-6);
    // Сводка по абсолютному уровню: все семь выше +20 DN (заложено +30).
    let above_20 = found
        .defects
        .excess_counts
        .iter()
        .find(|c| c.level_dn == 20.0)
        .expect("уровень 20");
    assert_eq!(above_20.pixels, 7);
    // Угол — свои три.
    let corner = report.series[0]
        .regions
        .iter()
        .find(|r| r.name == "corner_top_left")
        .expect("угол");
    assert_eq!(corner.dark.as_ref().expect("тёмный отчёт").defects.hot_pixels, 3);
    // Чистая серия: ни горячих, ни застрявших (ложных нет).
    let none = center_of(&report, "clean").dark.as_ref().expect("тёмный отчёт");
    assert_eq!(none.defects.hot_pixels, 0, "{:?}", none.defects);
    assert_eq!(none.defects.stuck_pixels, 0, "{:?}", none.defects);
}

#[test]
fn black_level_shift_is_measured_against_both_passport_levels() {
    let mut shifted = noisy_dark("shifted", 3);
    shifted.dark.black_shift_dn = 0.5;
    let report = analyze(&[shifted], "dark-black");
    let dark = center_of(&report, "shifted").dark.as_ref().expect("тёмный отчёт");
    for (position, channel) in dark.black.iter().enumerate() {
        // Допуск 0,15 DN: σ среднего по 64 кадрам ≈ 2/8 = 0,25 DN на пиксель, медиана по сотням пикселей точнее.
        assert!(
            (channel.median_minus_static_dn - 0.5).abs() < 0.15,
            "позиция {position}: чёрный − статический {} вместо 0,5",
            channel.median_minus_static_dn
        );
        let dynamic = channel
            .median_minus_dynamic_dn
            .expect("динамический чёрный есть в кадрах");
        assert!(
            (dynamic - 0.5).abs() < 0.15,
            "позиция {position}: − динамический {dynamic}"
        );
        assert!((channel.median_minus_static_normalized - 0.5 / RANGE).abs() < 0.15 / RANGE);
    }
}

#[test]
fn fixed_pattern_and_row_bands_are_found_and_pure_noise_is_not_blamed() {
    let mut patterned = noisy_dark("patterned", 4);
    // Неподвижный узор σ 1,5 DN при временном σ 2 DN: отношение 0,75 выше порога 0,3.
    patterned.dark.fixed_pattern_sigma_dn = 1.5;
    let mut banded = noisy_dark("banded", 5);
    // Шум строк σ 1 DN при σ пикселя 2 DN и 64 пикселях в строке (белый шум строки 0,25 DN): полоса 4×.
    banded.row_noise_sigma_dn = 1.0;
    let clean = noisy_dark("pure", 6);
    let report = analyze(&[patterned, banded, clean], "dark-pattern");

    let pattern = center_of(&report, "patterned").fixed_pattern.expect("узор");
    assert!(pattern.pattern_present, "{pattern:?}");
    for channel in pattern.channels {
        assert!(
            (channel.pattern_sigma_dn - 1.5).abs() < 0.25,
            "σ узора {} вместо заложенных 1,5 DN",
            channel.pattern_sigma_dn
        );
    }
    let bands = center_of(&report, "banded").bands;
    assert!(bands.temporal_row_bands_present, "{bands:?}");
    assert!(
        (bands.rows.temporal_sigma_dn - 1.0).abs() < 0.25,
        "σ временной полосы {} вместо заложенных 1 DN",
        bands.rows.temporal_sigma_dn
    );
    assert!(
        !bands.temporal_column_bands_present,
        "полос по столбцам не закладывали: {bands:?}"
    );

    // Чистый шум: ни узора, ни полос, ни связи соседей, и корреляции около нуля.
    let pure = center_of(&report, "pure");
    assert!(!pure.fixed_pattern.expect("узор").pattern_present);
    assert!(!pure.bands.temporal_row_bands_present && !pure.bands.fixed_row_bands_present);
    assert!(!pure.bands.temporal_column_bands_present && !pure.bands.fixed_column_bands_present);
    assert!(!pure.correlations.correlated_neighbours, "{:?}", pure.correlations);
    assert!(pure.correlations.same_channel_horizontal.abs() < 0.02);
    // «С какого ISO»: узор найден (ISO 1600 — единственный), у камеры есть явление DSNU.
    let onset = report
        .onsets
        .iter()
        .find(|o| o.camera == "2" && o.phenomenon == Phenomenon::Dsnu)
        .expect("ISO появления");
    assert_eq!(onset.first_iso, Some(1600));
}

/// Закрытый объектив, где каждый пятый пиксель «горячий» с повышенной дисперсией (как настоящие горячие).
fn dark_with_noisy_hot_pixels() -> SeriesRecipe {
    let mut recipe = noisy_dark("hotty", 7);
    recipe.dark.hot_pixels = (0..BUFFER_SIZE)
        .flat_map(|y| (0..BUFFER_SIZE).map(move |x| (x, y)))
        .filter(|(x, y)| (x * 7 + y * 13) % 5 == 0)
        .collect();
    recipe.dark.hot_offset_dn = 30.0;
    recipe.dark.hot_extra_sigma_dn = 8.0;
    recipe
}

#[test]
fn excluding_defective_pixels_lets_the_gate_judge_normal_pixels() {
    let dir = TestDir::new("dark-exclusion");
    let entries = write_all(dir.path(), &[dark_with_noisy_hot_pixels()]);
    let verdict_of = |exclude: bool| {
        let settings = noise_calibration::AnalysisSettings {
            exclude_defective_pixels: exclude,
            ..small_region_settings()
        };
        analyze_entries(dir.path(), &entries, &settings).expect("замер")
    };
    // Без исключения горячие пиксели (повышенная дисперсия при сигнале +30 DN) проваливают ворота.
    let kept = verdict_of(false);
    assert_eq!(
        kept.gate_verdict,
        noise_calibration::report::GateVerdict::Fail,
        "{:?}",
        kept.groups[0].gate
    );
    assert!(kept.groups[0].defect_exclusions.iter().all(|e| e.excluded_pixels == 0));
    // С исключением остаются нормальные пиксели, и верный профиль проходит.
    let excluded = verdict_of(true);
    assert_eq!(
        excluded.gate_verdict,
        noise_calibration::report::GateVerdict::Pass,
        "{:?}",
        excluded.groups[0].gate
    );
    let exclusion = &excluded.groups[0].defect_exclusions[0];
    assert!(
        exclusion.excluded_pixels > 700,
        "исключено {}",
        exclusion.excluded_pixels
    );
    assert_eq!(
        exclusion.source,
        noise_calibration::defect_map::DefectMapSource::OwnSeries
    );
}

#[test]
fn flat_series_take_the_defect_map_from_the_nearest_dark_iso_and_report_where_it_came_from() {
    // Тёмная серия на ISO 1600 с горячими; ровное поле на ISO 800 (ближайшая по логарифму тёмная — 1600,
    // так как 400 отсутствует) и на ISO 1600 (та же).
    let mut flat_same = SeriesRecipe::flat("flat_same", 1600, 0.1, 11);
    flat_same.profile = ProfileInFrames::Given(TRUE_NOISE);
    let mut flat_near = SeriesRecipe::flat("flat_near", 800, 0.1, 12);
    flat_near.profile = ProfileInFrames::Given(TRUE_NOISE);
    let dir = TestDir::new("dark-map-source");
    let entries = write_all(dir.path(), &[dark_with_noisy_hot_pixels(), flat_same, flat_near]);
    let report = analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер");
    let source_of = |series: &str| {
        report
            .groups
            .iter()
            .flat_map(|g| &g.defect_exclusions)
            .find(|e| e.series_id == series && e.region == "center")
            .map(|e| (e.source.clone(), e.excluded_pixels))
            .expect("исключение серии")
    };
    use noise_calibration::defect_map::DefectMapSource;
    assert!(
        matches!(source_of("flat_same").0, DefectMapSource::SameIso { .. }),
        "{:?}",
        source_of("flat_same")
    );
    assert!(matches!(
        source_of("flat_near").0,
        DefectMapSource::NearestIso { iso: 1600, .. }
    ));
    assert!(source_of("flat_near").1 > 700);
}

/// Закрытый объектив, где 2 % пикселей «подогреты» на 8 DN, а их дисперсия втрое выше (σ² = 4 → 12 DN²).
fn dark_with_warm_tail() -> SeriesRecipe {
    let mut recipe = noisy_dark("warm", 21);
    recipe.dark.hot_pixels = (0..BUFFER_SIZE)
        .flat_map(|y| (0..BUFFER_SIZE).map(move |x| (x, y)))
        .filter(|(x, y)| (x * 7 + y * 13) % 50 == 0)
        .collect();
    recipe.dark.hot_offset_dn = 8.0;
    // Добавочная σ = 2·√2 DN: полная дисперсия 4 + 8 = 12 DN².
    recipe.dark.hot_extra_sigma_dn = 2.0 * 2f64.sqrt();
    recipe
}

#[test]
fn warm_dark_tail_stays_out_of_the_model_but_is_reported_with_its_share() {
    let report = analyze(&[dark_with_warm_tail()], "dark-tail");
    // Ворота по верной модели проходят: подогретые 2 % не образуют отдельных корзин и почти не двигают среднее.
    assert_eq!(
        report.gate_verdict,
        noise_calibration::report::GateVerdict::Pass,
        "{:?}",
        report.groups[0].gate
    );
    assert!(
        report.groups[0]
            .bins
            .iter()
            .all(|bin| bin.level == noise_calibration::binning::BinLevel::Dark)
    );
    // Хвост описан: доля около 2 %, дисперсия около втрое выше остальных, и это видно в находках.
    let tail = center_of(&report, "warm").dark.as_ref().expect("тёмный отчёт").tail;
    assert!(
        (0.012..0.03).contains(&tail.tail_fraction),
        "доля хвоста {}",
        tail.tail_fraction
    );
    let ratio = tail.tail_to_bulk_variance.expect("отношение дисперсий");
    assert!((2.0..4.5).contains(&ratio), "дисперсия хвоста в {ratio} раз выше");
    assert!(
        report.findings.iter().any(|f| f.message.contains("тёмный хвост")),
        "{:?}",
        report.findings
    );
    // Чистая тёмная серия хвоста не даёт.
    let clean = analyze(&[noisy_dark("clean2", 22)], "dark-tail-clean");
    assert_eq!(
        center_of(&clean, "clean2")
            .dark
            .as_ref()
            .expect("тёмный отчёт")
            .tail
            .tail_pixels,
        0
    );
}
