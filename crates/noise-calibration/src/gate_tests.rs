//! Тесты ворот на корзинах с известными суммами: допуск, исходы без профиля, вердикты.

use noise_model::QuadPosition;

use super::*;
use crate::binning::{BinKey, BinLevel};

/// Набор из одной корзины позиции 0: `pixels` пикселей, измерено = `measured_over_profile · профиль`.
fn bins_with_ratio(measured_over_profile: f64, pixels: u64, signal: f64) -> BinSet {
    let predicted_each = 2e-5;
    let sums = BinSums {
        pixels,
        degrees_of_freedom: pixels as f64 * 127.0,
        sum_signal: signal * pixels as f64,
        sum_variance: measured_over_profile * predicted_each * pixels as f64,
        profile_pixels: pixels,
        profile_measured_sum: measured_over_profile * predicted_each * pixels as f64,
        profile_predicted_sum: predicted_each * pixels as f64,
    };
    let mut other = BinSet::default();
    // Набор собирается через публичный `absorb` из одиночной корзины: прямого конструктора у набора нет.
    let mut single = BinSet::default();
    single.absorb_single_for_test(
        BinKey {
            position: 0,
            level: BinLevel::Step(5),
        },
        sums,
    );
    other.absorb(&single);
    other
}

fn gate(bins: &BinSet, unavailability: Option<ProfileUnavailability>) -> GateOutcome {
    gate_position(
        &GateInputs {
            bins,
            position: QuadPosition::all()[0],
            quantization_variance: 0.0,
            unavailability,
        },
        &AnalysisSettings::default(),
    )
}

#[test]
fn deviation_within_tolerance_passes_and_beyond_fails() {
    let close = gate(&bins_with_ratio(1.08, 5000, 0.1), None);
    match close {
        GateOutcome::Pass { max_deviation, .. } => assert!((max_deviation - 0.08).abs() < 1e-9),
        other => panic!("ожидался проход, получено {other:?}"),
    }
    let far = gate(&bins_with_ratio(1.3, 5000, 0.1), None);
    match far {
        GateOutcome::Fail { max_deviation, .. } => assert!((max_deviation - 0.3).abs() < 1e-9),
        other => panic!("ожидался провал, получено {other:?}"),
    }
    // Занижение тоже провал: отклонение по модулю.
    assert!(matches!(
        gate(&bins_with_ratio(0.7, 5000, 0.1), None),
        GateOutcome::Fail { .. }
    ));
}

#[test]
fn sparse_bins_and_out_of_range_signal_give_no_data_not_pass() {
    // Корзина с 10 пикселями слишком редкая.
    assert!(matches!(
        gate(&bins_with_ratio(5.0, 10, 0.1), None),
        GateOutcome::NoData {
            reason: NoDataReason::NoBinsInWorkingRange
        }
    ));
    // Сигнал 0,8 выше рабочего диапазона (0,5).
    assert!(matches!(
        gate(&bins_with_ratio(5.0, 5000, 0.8), None),
        GateOutcome::NoData { .. }
    ));
}

#[test]
fn missing_profile_outcomes_stay_distinct() {
    let no_profile = BinSet::default();
    assert!(matches!(
        gate(&no_profile, Some(ProfileUnavailability::Absent)),
        GateOutcome::ProfileAbsent
    ));
    match gate(&no_profile, Some(ProfileUnavailability::Rejected("S = 0".to_owned()))) {
        GateOutcome::ProfileRejected { reason } => assert_eq!(reason, "S = 0"),
        other => panic!("ожидался отказ профиля, получено {other:?}"),
    }
}

#[test]
fn quantization_changes_only_the_separate_deviation() {
    // Измеренное = профиль + 1/12 DN² в нормированных единицах: как есть — отклонение, без квантования — нет.
    let quantization = (1.0 / 12.0) / (959.0 * 959.0);
    let pixels = 5000u64;
    let predicted_each = 1e-7;
    let sums = BinSums {
        pixels,
        degrees_of_freedom: 1.0,
        sum_signal: 0.0,
        sum_variance: (predicted_each + quantization) * pixels as f64,
        profile_pixels: pixels,
        profile_measured_sum: (predicted_each + quantization) * pixels as f64,
        profile_predicted_sum: predicted_each * pixels as f64,
    };
    let mut bins = BinSet::default();
    bins.absorb_single_for_test(
        BinKey {
            position: 0,
            level: BinLevel::Dark,
        },
        sums,
    );
    let outcome = gate_position(
        &GateInputs {
            bins: &bins,
            position: QuadPosition::all()[0],
            quantization_variance: quantization,
            unavailability: None,
        },
        &AnalysisSettings::default(),
    );
    match outcome {
        GateOutcome::Fail {
            max_deviation,
            max_deviation_without_quantization,
            ..
        } => {
            assert!(max_deviation > 0.5, "{max_deviation}");
            assert!(
                max_deviation_without_quantization < 1e-9,
                "{max_deviation_without_quantization}"
            );
        }
        other => panic!("ожидался провал, получено {other:?}"),
    }
}

#[test]
fn verdict_ranks_failure_above_incomplete_above_pass() {
    let pass = GateOutcome::Pass {
        max_deviation: 0.0,
        max_deviation_without_quantization: 0.0,
        worst_signal: 0.0,
    };
    let fail = GateOutcome::Fail {
        max_deviation: 1.0,
        max_deviation_without_quantization: 1.0,
        worst_signal: 0.0,
    };
    assert_eq!(verdict_of([&pass, &pass]), GateVerdict::Pass);
    assert_eq!(
        verdict_of([&pass, &GateOutcome::ProfileAbsent]),
        GateVerdict::Incomplete
    );
    assert_eq!(verdict_of([&GateOutcome::ProfileAbsent, &fail]), GateVerdict::Fail);
}

#[test]
fn dark_bin_with_slightly_negative_mean_still_counts_as_working_range() {
    // Закрытый объектив: средний сигнал тёмной корзины чуть ниже нуля (шум и сдвиг чёрного), но именно она
    // меряет шум чтения — без неё замер закрытого объектива выдавал бы «нет данных».
    let sums = BinSums {
        pixels: 5000,
        degrees_of_freedom: 1.0,
        sum_signal: -0.0003 * 5000.0,
        sum_variance: 2e-6 * 5000.0 * 1.5,
        profile_pixels: 5000,
        profile_measured_sum: 2e-6 * 5000.0 * 1.5,
        profile_predicted_sum: 2e-6 * 5000.0,
    };
    let mut bins = BinSet::default();
    bins.absorb_single_for_test(
        BinKey {
            position: 0,
            level: BinLevel::Dark,
        },
        sums,
    );
    match gate(&bins, None) {
        GateOutcome::Fail { max_deviation, .. } => assert!((max_deviation - 0.5).abs() < 1e-9),
        other => panic!("ожидался провал с отклонением 50 %, получено {other:?}"),
    }
    assert!(bin_in_working_range(
        &BinKey {
            position: 0,
            level: BinLevel::Dark
        },
        &sums,
        &AnalysisSettings::default()
    ));
}
