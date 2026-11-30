//! Мерцание света: помечается, поправка возвращает заложенный шум; шум строк за мерцание не принимается.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use common::*;
use noise_calibration::flicker::FlickerAssessment;
use noise_calibration::pipeline::analyze_entries;
use noise_calibration::report::{FitData, FitReport, Report};

fn analyze(recipes: &[SeriesRecipe], label: &str) -> Report {
    let dir = TestDir::new(label);
    let entries = write_all(dir.path(), recipes);
    analyze_entries(dir.path(), &entries, &small_region_settings()).expect("замер")
}

/// Мерцание 8 % по строкам и 5 % по кадру: на ярких ступенях это десятки и сотни DN² сверх шума.
const FLICKER: Flicker = Flicker {
    row_amplitude: 0.08,
    frame_amplitude: 0.05,
};

#[test]
fn flicker_is_flagged_and_the_correction_restores_the_baked_in_noise() {
    let report = analyze(
        &flat_ladder("flicker", 400, |recipe| {
            // На тёмной ступени мерцать нечему (умножается нулевой сигнал).
            if recipe.base_signal > 0.0 {
                recipe.flicker = Some(FLICKER);
            }
        }),
        "flicker",
    );
    let group = report.groups.iter().find(|g| g.iso == 400).expect("группа");
    for series in report.series.iter().filter(|s| s.series_id != "flicker_0") {
        assert!(
            series.light_flicker,
            "{} должна быть помечена light_flicker",
            series.series_id
        );
        let center = series.regions.iter().find(|r| r.name == "center").expect("центр");
        assert_eq!(center.fit_data, FitData::FlickerCorrected);
        let FlickerAssessment::Measured(measurement) = center.flicker else {
            panic!("мерцание должно быть измерено: {:?}", center.flicker);
        };
        // Величина колебаний найдена: заложено 8 % по строкам и 5 % по кадру (СКО синуса = амплитуда/√2).
        let expected_row = 0.08 / 2f64.sqrt();
        assert!(
            (measurement.row_modulation_rms / expected_row - 1.0).abs() < 0.25,
            "{}: размах по строкам {} против заложенного ~{expected_row}",
            series.series_id,
            measurement.row_modulation_rms
        );
        // Дисперсия сырых данных заметно выше заложенной, поправленная — рядом с ней (по позициям).
        let effect = center.variance_effect;
        let corrected = effect.flicker_corrected_dn2.expect("поправленная дисперсия");
        for position in 0..4 {
            let signal = series_signal(series.series_id.as_str(), position);
            let (shot, read) = TRUE_NOISE[position];
            let expected_dn2 = (shot * signal + read) * RANGE * RANGE + 1.0 / 12.0;
            // На ярких ступенях мерцание заметно раздувает сырую дисперсию (на тусклых оно тонет в шуме).
            if series_index(series.series_id.as_str()) >= 3 {
                assert!(
                    effect.raw_dn2[position] > 1.25 * expected_dn2,
                    "{} поз. {position}: сырая дисперсия {} не выше заложенной {expected_dn2} — мерцание не видно",
                    series.series_id,
                    effect.raw_dn2[position]
                );
            }
            assert!(
                (corrected[position] / expected_dn2 - 1.0).abs() < 0.12,
                "{} поз. {position}: после поправки {} против заложенной {expected_dn2}",
                series.series_id,
                corrected[position]
            );
        }
    }
    // Тёмная ступень не помечена: в темноте мерцание не определено.
    let dark = report
        .series
        .iter()
        .find(|s| s.series_id == "flicker_0")
        .expect("тёмная серия");
    assert!(!dark.light_flicker);
    assert!(matches!(
        dark.regions[0].flicker,
        FlickerAssessment::NotApplicable { .. }
    ));
    // Подгонка по поправленным данным возвращает заложенные S (в допуске).
    for (position, fit) in group.fits.iter().enumerate() {
        let FitReport::Fitted(numbers) = &fit.measured else {
            panic!("позиция {position}: подгонки нет");
        };
        assert!(
            (numbers.shot / TRUE_NOISE[position].0 - 1.0).abs() < 0.12,
            "позиция {position}: S {} против {}",
            numbers.shot,
            TRUE_NOISE[position].0
        );
    }
}

/// Номер ступени лестницы по номеру серии (`flicker_3` → 3).
fn series_index(series_id: &str) -> usize {
    series_id
        .rsplit('_')
        .next()
        .and_then(|n| n.parse().ok())
        .expect("номер ступени")
}

/// Средний нормированный сигнал области позиции `position` в серии лестницы (ровный сигнал со средним 1).
fn series_signal(series_id: &str, position: usize) -> f64 {
    let index = series_index(series_id);
    let scale = [0.6, 1.0, 1.0, 0.5][position];
    LIGHT_LEVELS[index] * scale
}

#[test]
fn additive_row_noise_is_not_mistaken_for_light_flicker() {
    // Шум строк 1,5 DN добавляется ко всей строке одинаково (не умножает сигнал) — это сенсор, не свет.
    let report = analyze(
        &flat_ladder("rownoise", 400, |recipe| recipe.row_noise_sigma_dn = 1.5),
        "rownoise",
    );
    assert!(
        report.series.iter().all(|series| !series.light_flicker),
        "шум строк принят за мерцание: {:?}",
        report
            .series
            .iter()
            .map(|s| (&s.series_id, s.light_flicker))
            .collect::<Vec<_>>()
    );
    // Зато временные полосы по строкам видны (на закрытом объективе и ровном поле одинаково).
    let center = report.series[2]
        .regions
        .iter()
        .find(|r| r.name == "center")
        .expect("центр");
    assert!(center.bands.temporal_row_bands_present, "{:?}", center.bands);
    assert!(center.bands.rows.observed_to_white > 1.5, "{:?}", center.bands.rows);
    // Сырые данные в подгонку и пошли: поправки нет.
    assert_eq!(center.fit_data, FitData::Raw);
}
