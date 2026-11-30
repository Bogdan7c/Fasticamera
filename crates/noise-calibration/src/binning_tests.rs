//! Тесты корзин: уровни, исключение пересвета, слияние наборов.

use noise_model::{ChannelNoise, NoiseModel};

use super::*;
use crate::geometry::PlaneGeometry;
use crate::levels::LevelsSource;
use crate::temporal::TemporalStats;

fn levels() -> ChannelLevels {
    ChannelLevels {
        black: [64.0; 4],
        white: 1023.0,
        source: LevelsSource::Static,
    }
}

/// Статистика 4×1: средние в DN и одинаковая дисперсия 2 DN², у пикселя 3 — отсчёты в белом.
fn stats() -> TemporalStats {
    TemporalStats {
        geometry: PlaneGeometry {
            left: 0,
            top: 0,
            width: 4,
            height: 1,
        },
        frame_count: 11,
        mean: vec![64.0, 64.0 + 95.9, 64.0 + 959.0 * 0.95, 64.0 + 479.5],
        variance: vec![2.0; 4],
        saturated_samples: vec![0, 0, 0, 3],
    }
}

#[test]
fn levels_grow_with_signal_and_dark_floor_catches_black() {
    let settings = AnalysisSettings::default();
    assert_eq!(level_of_signal(0.0, &settings), BinLevel::Dark);
    assert_eq!(level_of_signal(-0.01, &settings), BinLevel::Dark);
    let low = level_of_signal(0.01, &settings);
    let high = level_of_signal(0.4, &settings);
    assert!(low < high, "{low:?} должен быть ниже {high:?}");
    // Граница корзины содержит свой сигнал.
    if let BinLevel::Step(_) = high {
        let (lower, upper) = level_bounds(high, &settings);
        assert!(lower <= 0.4 && 0.4 < upper);
    }
}

#[test]
fn saturated_pixels_are_left_out_and_sums_hold_the_measurement() {
    let settings = AnalysisSettings::default();
    let model = NoiseModel::from_channels([ChannelNoise { shot: 1e-4, read: 1e-6 }; 4]).unwrap();
    let set = bin_region(
        &stats(),
        &levels(),
        &settings,
        Some(&model),
        BinningMode::BySignal,
        None,
    );
    // Пиксель 2 (сигнал 0,95 > 0,9) и пиксель 3 (отсчёты в белом) не вошли.
    let pixels: u64 = set.iter().map(|(_, sums)| sums.pixels).sum();
    assert_eq!(pixels, 2);
    // Дисперсия 2 DN² в нормированных: 2 / 959².
    let (_, dark) = set.iter().find(|(key, _)| key.level == BinLevel::Dark).unwrap();
    assert!((dark.mean_variance() - 2.0 / (959.0 * 959.0)).abs() < 1e-15);
    assert_eq!(dark.degrees_of_freedom, 10.0);
    // Профиль в пикселе с сигналом 0,1: 1e-4·0,1 + 1e-6.
    let (_, bright) = set.iter().find(|(key, _)| key.level != BinLevel::Dark).unwrap();
    assert!((bright.profile_predicted_sum - (1e-4 * 0.1 + 1e-6)).abs() < 1e-9);
    assert_eq!(bright.profile_pixels, 1);
}

#[test]
fn absorb_adds_sums_of_equal_keys_and_keeps_missing_profile_apart() {
    let settings = AnalysisSettings::default();
    let without_profile = bin_region(&stats(), &levels(), &settings, None, BinningMode::BySignal, None);
    let mut doubled = BinSet::default();
    doubled.absorb(&without_profile);
    doubled.absorb(&without_profile);
    let total: u64 = doubled.iter().map(|(_, sums)| sums.pixels).sum();
    assert_eq!(total, 4);
    assert!(doubled.iter().all(|(_, sums)| sums.profile_pixels == 0));
}

#[test]
fn excluded_pixels_do_not_enter_any_bin() {
    let settings = AnalysisSettings::default();
    // Пиксель 0 (тёмный) исключён картой дефектов: в корзинах остаётся только пиксель 1.
    let mask = [true, false, false, false];
    let set = bin_region(&stats(), &levels(), &settings, None, BinningMode::BySignal, Some(&mask));
    let pixels: u64 = set.iter().map(|(_, sums)| sums.pixels).sum();
    assert_eq!(pixels, 1);
    assert!(set.iter().all(|(key, _)| key.level != BinLevel::Dark));
}

#[test]
fn single_dark_point_collects_every_normal_pixel_in_one_bin_with_the_true_mean() {
    let settings = AnalysisSettings::default();
    // Пиксель 1 «подогрет» (+95,9 DN), но в режиме тёмной точки он не образует отдельную корзину.
    let set = bin_region(&stats(), &levels(), &settings, None, BinningMode::SingleDarkPoint, None);
    // Пиксели 0 и 1 лежат в разных позициях квадрата: по одной тёмной корзине на позицию, настоящий сигнал сохранён.
    let bins: Vec<_> = set.iter().collect();
    assert_eq!(bins.len(), 2);
    assert!(
        bins.iter()
            .all(|(key, sums)| key.level == BinLevel::Dark && sums.pixels == 1)
    );
    let mut signals: Vec<f64> = bins.iter().map(|(_, sums)| sums.mean_signal()).collect();
    signals.sort_by(f64::total_cmp);
    assert!(
        signals[0].abs() < 1e-9 && (signals[1] - 0.1).abs() < 1e-9,
        "{signals:?}"
    );
}
