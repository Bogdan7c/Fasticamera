//! Тесты мерцания: нулевое ожидание шума даёт явный исход, а не NaN и «нет мерцания».

use super::*;
use crate::geometry::PlaneGeometry;
use crate::levels::{ChannelLevels, LevelsSource};
use crate::loader::RegionRole;

#[test]
fn zero_noise_expectation_is_reported_not_turned_into_nan_or_a_quiet_no() {
    let geometry = PlaneGeometry {
        left: 0,
        top: 0,
        width: 8,
        height: 8,
    };
    // Свет есть, каналы строки различаются (200 и 500 над чёрным), но кадры одинаковы: дисперсия пикселей 0.
    let frame: Vec<u16> = (0..64).map(|index| if index % 2 == 0 { 264 } else { 564 }).collect();
    let region = RegionFrames {
        name: "r".to_owned(),
        geometry,
        role: RegionRole::Reference,
        frames: vec![frame; 8],
    };
    let levels = ChannelLevels {
        black: [64.0; 4],
        white: 1023.0,
        source: LevelsSource::Static,
    };
    let stats = TemporalStats {
        geometry,
        frame_count: 8,
        mean: vec![0.0; 64],
        variance: vec![0.0; 64],
        saturated_samples: vec![0; 64],
    };
    let analysis = analyze_flicker(&region, &levels, &stats, &AnalysisSettings::default());
    assert_eq!(analysis.assessment, FlickerAssessment::NoiseExpectationUnavailable);
    assert!(analysis.correction.is_none());
}
