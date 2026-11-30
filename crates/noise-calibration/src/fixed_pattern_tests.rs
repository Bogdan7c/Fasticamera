//! Тесты неподвижного узора: «мало данных» отличимо от «узора нет», заложенный узор находится.

use super::*;
use crate::geometry::PlaneGeometry;
use crate::levels::{ChannelLevels, LevelsSource};

fn levels() -> ChannelLevels {
    ChannelLevels {
        black: [64.0; 4],
        white: 1023.0,
        source: LevelsSource::Static,
    }
}

/// Статистика `size × size`: среднее 100 + детерминированный «узор» амплитуды `pattern_dn`, дисперсия 4 DN².
fn stats(size: u32, pattern_dn: f64) -> TemporalStats {
    let geometry = PlaneGeometry {
        left: 0,
        top: 0,
        width: size,
        height: size,
    };
    let mean = (0..size * size)
        .map(|index| {
            100.0
                + pattern_dn
                    * if (index.wrapping_mul(2_654_435_761u32) >> 7) % 2 == 0 {
                        1.0
                    } else {
                        -1.0
                    }
        })
        .collect();
    TemporalStats {
        geometry,
        frame_count: 64,
        mean,
        variance: vec![4.0; (size * size) as usize],
        saturated_samples: vec![0; (size * size) as usize],
    }
}

#[test]
fn region_too_small_for_the_window_is_insufficient_data_not_absence_of_pattern() {
    // 8×8 пикселей: решётка позиции 4×4, окно радиуса 4 в неё не помещается — остатков нет.
    let report = measure_prnu(&stats(8, 5.0), &levels(), &AnalysisSettings::default());
    assert_eq!(report.availability, PatternAvailability::InsufficientData);
    assert!(!report.pattern_present);
    assert!(report.channels.iter().all(|c| c.pixels_evaluated == 0));
}

#[test]
fn planted_pattern_is_measured_and_flagged_when_data_suffices() {
    // Узор ±5 DN при временном σ² = 4/64 в среднем: узор очевиден; 64×64 хватает для окна.
    let report = measure_dsnu(&stats(64, 5.0), &AnalysisSettings::default());
    assert_eq!(report.availability, PatternAvailability::Measured);
    assert!(report.pattern_present);
    for channel in report.channels {
        assert!(
            (channel.pattern_sigma_dn - 5.0).abs() < 0.3,
            "{}",
            channel.pattern_sigma_dn
        );
    }
    let flat = measure_dsnu(&stats(64, 0.0), &AnalysisSettings::default());
    assert_eq!(flat.availability, PatternAvailability::Measured);
    assert!(!flat.pattern_present);
}
