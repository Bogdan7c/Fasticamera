//! Замер возвращает заложенные `S` и `O`; ворота пропускают верный профиль и ловят испорченный там, где надо.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use common::*;
use noise_calibration::pipeline::analyze_entries;
use noise_calibration::report::{
    ChannelFitReport, FitReport, GateOutcome, GateVerdict, GroupReport, NoDataReason, Report,
};

fn analyze(recipes: &[SeriesRecipe], label: &str) -> Report {
    let dir = TestDir::new(label);
    let entries = write_all(dir.path(), recipes);
    analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер")
}

fn group<'a>(report: &'a Report, camera: &str, iso: u32) -> &'a GroupReport {
    report
        .groups
        .iter()
        .find(|g| g.camera == camera && g.iso == iso)
        .unwrap_or_else(|| panic!("нет группы камера {camera}, ISO {iso}"))
}

fn fitted(fit: &ChannelFitReport) -> &noise_calibration::report::FitNumbers {
    match &fit.measured {
        FitReport::Fitted(numbers) => numbers,
        other => panic!("позиция {}: подгонки нет: {other:?}", fit.position),
    }
}

/// Допуск на `S`: по каждой позиции после объединения четырёх серий в корзинах по ≥150 пикселей при 64 кадрах
/// относительная ошибка средней дисперсии корзины ≈ sqrt(2/(63·150)) ≈ 1,5 %; подгонка по ≥ 3 корзинам даёт
/// ошибку наклона порядка 3–4 %, 10 % — запас в ~2,5 σ.
const SHOT_TOLERANCE: f64 = 0.10;
/// Допуск на `O`: определяется тёмной корзиной (пикселей много), ошибка ≈ 1–2 %; 10 % — запас.
const READ_TOLERANCE: f64 = 0.10;

#[test]
fn measured_shot_and_read_noise_match_the_ones_baked_into_the_frames() {
    let report = analyze(&flat_ladder("clean", 400, |_| {}), "measure");
    let group = group(&report, "2", 400);
    assert_eq!(group.fits.len(), 4);
    for (position, fit) in group.fits.iter().enumerate() {
        let numbers = fitted(fit);
        let (shot, read) = TRUE_NOISE[position];
        // `O` как измерено включает квантование до целых DN: 1/12 DN² в нормированных единицах.
        let quantization = (1.0 / 12.0) / (RANGE * RANGE);
        assert!(
            (numbers.shot / shot - 1.0).abs() < SHOT_TOLERANCE,
            "позиция {position}: S измерено {} против заложенного {shot}",
            numbers.shot
        );
        assert!(
            (numbers.read / (read + quantization) - 1.0).abs() < READ_TOLERANCE,
            "позиция {position}: O измерено {} против заложенного {} (с квантованием)",
            numbers.read,
            read + quantization
        );
        // Без квантования `O` возвращается к заложенному.
        assert!(
            (numbers.read_without_quantization / read - 1.0).abs() < READ_TOLERANCE,
            "позиция {position}: O без квантования {} против {read}",
            numbers.read_without_quantization
        );
        // Повторяемость показана рядом: оценки по половинам существуют и близки к полной.
        let first = numbers.shot_first_half.expect("S по первой половине");
        let second = numbers.shot_second_half.expect("S по второй половине");
        assert!((first / shot - 1.0).abs() < 0.2 && (second / shot - 1.0).abs() < 0.2);
        assert!(numbers.shot_half_difference.expect("разница половин") < 0.2 * shot);
    }
    // Чистые данные не помечаются мерцанием, а верный профиль даёт вердикт «годен».
    assert!(report.series.iter().all(|series| !series.light_flicker));
    assert_eq!(group.verdict, GateVerdict::Pass, "{:?}", group.gate);
    assert_eq!(report.gate_verdict, GateVerdict::Pass);
}

fn with_profile(profile: [Channel; 4]) -> Vec<SeriesRecipe> {
    flat_ladder("gate", 400, |recipe| recipe.profile = ProfileInFrames::Given(profile))
}

fn outcomes(report: &Report) -> Vec<&GateOutcome> {
    group(report, "2", 400)
        .gate
        .iter()
        .map(|channel| &channel.outcome)
        .collect()
}

#[test]
fn spoiled_profile_fails_exactly_on_the_spoiled_channel() {
    // Профиль позиции 2: S ×1,3 (измеренная дисперсия при сигнале будет на 23 % ниже профиля).
    let mut spoiled = TRUE_NOISE;
    spoiled[2].0 *= 1.3;
    let report = analyze(&with_profile(spoiled), "gate-shot");
    let results = outcomes(&report);
    for (position, outcome) in results.iter().enumerate() {
        if position == 2 {
            assert!(
                matches!(outcome, GateOutcome::Fail { .. }),
                "позиция 2 должна провалить: {outcome:?}"
            );
        } else {
            assert!(
                matches!(outcome, GateOutcome::Pass { .. }),
                "позиция {position} должна пройти: {outcome:?}"
            );
        }
    }
    assert_eq!(report.gate_verdict, GateVerdict::Fail);

    // Профиль позиции 1: O ×2 — провал на тёмной корзине (измерено вдвое ниже профиля).
    let mut spoiled_read = TRUE_NOISE;
    spoiled_read[1].1 *= 2.0;
    let report = analyze(&with_profile(spoiled_read), "gate-read");
    let results = outcomes(&report);
    assert!(matches!(results[1], GateOutcome::Fail { .. }), "{:?}", results[1]);
    assert!(matches!(results[0], GateOutcome::Pass { .. }), "{:?}", results[0]);
    assert!(matches!(results[3], GateOutcome::Pass { .. }), "{:?}", results[3]);
}

#[test]
fn missing_rejected_and_unmeasured_profiles_are_distinct_outcomes() {
    // Нет профиля в кадрах.
    let absent = analyze(
        &flat_ladder("absent", 400, |recipe| recipe.profile = ProfileInFrames::Absent),
        "absent",
    );
    assert!(
        outcomes(&absent)
            .iter()
            .all(|o| matches!(o, GateOutcome::ProfileAbsent))
    );
    assert_eq!(group(&absent, "2", 400).verdict, GateVerdict::Incomplete);
    // Измеренное при этом есть: отсутствие профиля не мешает замеру.
    assert!(matches!(
        group(&absent, "2", 400).fits[0].measured,
        FitReport::Fitted(_)
    ));
    assert!(group(&absent, "2", 400).fits[0].phone.is_none());

    // Профиль с нулевым S отвергнут проверкой правдоподобия.
    let mut zero_shot = TRUE_NOISE;
    zero_shot[0].0 = 0.0;
    let rejected = analyze(&with_profile(zero_shot), "rejected");
    assert!(
        outcomes(&rejected)
            .iter()
            .all(|o| matches!(o, GateOutcome::ProfileRejected { .. })),
        "{:?}",
        outcomes(&rejected)
    );

    // Камера 3 снята только на ISO 800, камера 2 — на ISO 400 и 800: для камеры 3 на ISO 400 нет данных.
    let mut recipes = flat_ladder("cam2_400", 400, |_| {});
    recipes.extend(flat_ladder("cam2_800", 800, |_| {}));
    recipes.extend(flat_ladder("cam3_800", 800, |recipe| recipe.camera = "3"));
    let mixed = analyze(&recipes, "missing-iso");
    let missing = group(&mixed, "3", 400);
    assert!(missing.series_ids.is_empty());
    assert!(missing.gate.iter().all(|g| matches!(
        g.outcome,
        GateOutcome::NoData {
            reason: NoDataReason::NoSeriesForIso
        }
    )));
    assert_eq!(missing.verdict, GateVerdict::Incomplete);
    assert_eq!(group(&mixed, "3", 800).verdict, GateVerdict::Pass);
}

/// Лестница, где 0,3 % пикселей (`period` 333) шумят с вдвое-втрое большей дисперсией.
fn ladder_with_noisy_pixels() -> Vec<SeriesRecipe> {
    flat_ladder("noisy", 400, |recipe| {
        recipe.frames = 128;
        recipe.noisy_pixels = Some(NoisyPixels {
            period: 333,
            variance_factor: 3.0,
        });
    })
}

#[test]
fn gate_judges_series_points_and_noisy_pixels_are_reported_as_a_share() {
    let report = analyze(&ladder_with_noisy_pixels(), "noisy");
    let group = group(&report, "2", 400);
    // Ворота идут по точкам серий (среднее по всем пикселям): 0,3 % шумных почти не двигают среднюю дисперсию.
    assert_eq!(group.verdict, GateVerdict::Pass, "{:?}", group.gate);
    assert!(group.bins.iter().all(|row| row.used_in_fit == (row.pixels >= 150)));
    assert!(
        group.bins.iter().all(|row| matches!(
            row.level,
            noise_calibration::binning::BinLevel::Dark | noise_calibration::binning::BinLevel::SeriesPoint(_)
        )),
        "в подгонку и ворота идут только точки серий, не корзины по сигналу"
    );
    // Корзины по сигналу остаются диагностикой и в подгонку не входят: точек столько, сколько серий × позиций
    // (или меньше, если точки одного уровня слились в тёмную).
    assert!(group.bins.len() <= 5 * 4 * 2, "{}", group.bins.len());
    assert!(!group.diagnostic_bins.is_empty());
    // «Плечи» корзин по сигналу (мало пикселей, края распределения средних) отклоняются от модели больше допуска,
    // но не входят в ворота: гейт их не берёт, и вердикт выше остаётся «годен».
    assert!(
        group
            .diagnostic_bins
            .iter()
            .any(|row| !row.in_working_range && row.measured_to_profile.is_some_and(|ratio| (ratio - 1.0).abs() > 0.10)),
        "в синтетике нет плеча с отклонением больше допуска"
    );
    // Доля шумных найдена верно: заложено 0,3 % (1/333).
    let noisy = group.noisy_pixels.expect("доля шумных пикселей");
    assert!(noisy.threshold_is_statistically_safe);
    assert!(
        (0.0015..0.005).contains(&noisy.share),
        "доля {} при заложенных 0,3 % ({} из {})",
        noisy.share,
        noisy.noisy_pixels,
        noisy.pixels_checked
    );
    // Промах самой модели (профиль вдвое ниже истины) долю шумных не раздувает: поправка серии его снимает.
    let mut halved = ladder_with_noisy_pixels();
    for recipe in &mut halved {
        recipe.profile = ProfileInFrames::Given(TRUE_NOISE.map(|(shot, read)| (shot * 0.5, read * 0.5)));
    }
    let mismatched = analyze(&halved, "noisy-halved");
    let share = group_of(&mismatched).noisy_pixels.expect("доля").share;
    assert!((0.0015..0.005).contains(&share), "доля при неверной модели {share}");
    // Чистые данные ложных шумных пикселей не дают.
    let clean = analyze(&flat_ladder("clean", 400, |recipe| recipe.frames = 128), "noisy-clean");
    let clean_noisy = group_of(&clean).noisy_pixels.expect("доля");
    assert_eq!(clean_noisy.noisy_pixels, 0, "{clean_noisy:?}");
}

fn group_of(report: &Report) -> &GroupReport {
    &report.groups[0]
}
