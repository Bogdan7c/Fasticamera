use camera_contract::geometry::PixelSize;
use noise_model::{AppliedGain, ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::cell_driver::CellSlot;
use crate::clip::{ClipLevel, SaturationLevel};
use crate::driver::{FrameInput, RuleViolation};
use crate::exposure::ExposureRatio;
use crate::ledger::{FoldAlignment, FoldPlan, FrameDecision};
use crate::memory::{SaturationMap, TemporalMemory};
use crate::noise_thresholds::{NoiseThresholds, SampleNoise};
use crate::params::{AccumulationLimit, AlignmentTolerance, HistorySampler, TemporalParams};
use crate::plane::{BayerLayout, ClipPlane, CountPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};
use crate::rule::SameColourNeighbourhood;

/// Шум с заметным шумом чтения: σ² = 1e-4 при нуле сигнала (σ = 0,01).
fn noise() -> SampleNoise {
    let model = NoiseModel::from_channels([ChannelNoise { shot: 1e-3, read: 1e-4 }; 4]).unwrap();
    match NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    }) {
        NoiseThresholds::Ready(noise) => noise,
        NoiseThresholds::Unavailable(reason) => panic!("{reason:?}"),
    }
}

fn geometry() -> PlaneGeometry {
    PlaneGeometry::new(PixelSize::new(2, 2), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb).unwrap()
}

fn history(value: f32, count: f32) -> WarpedHistory {
    WarpedHistory {
        value,
        count,
        clip: SampleClip::BelowClip,
        saturation: SensorSaturation::Unsaturated,
    }
}

fn sample(noise: &SampleNoise, slot: CellSlot, current: f32, history: Option<WarpedHistory>) -> SampleContext<'_> {
    let (x, y) = slot.offset();
    SampleContext {
        x,
        y,
        colour: geometry().colour_at(x, y),
        quad: geometry().quad_position(x, y),
        current,
        gain: AppliedGain::UNITY,
        current_clip: SampleClip::BelowClip,
        current_saturation: SensorSaturation::Unsaturated,
        neighbours: SameColourNeighbourhood::from_lookup(|_, _| Some(current)),
        history,
        exposure_ratio: ExposureRatio::UNITY,
        alignment: FoldAlignment::AssumedStatic,
        limit: AccumulationLimit::new(16.0).unwrap(),
        noise,
    }
}

/// Ячейка: у всех четырёх отсчётов история `history_value` с `count` кадрами, текущие — `currents`.
fn cell<'a>(noise: &'a SampleNoise, currents: [f32; 4], history_value: f32, count: f32) -> CellContext<'a> {
    CellContext {
        samples: CellSlot::ALL.map(|slot| {
            Some(sample(
                noise,
                slot,
                currents[slot.index()],
                Some(history(history_value, count)),
            ))
        }),
    }
}

fn fold(rule: &NoiseCheckRule, cell: &CellContext<'_>) -> [FoldedSample; 4] {
    rule.fold_cell(cell).unwrap().map(Option::unwrap)
}

#[test]
fn deviation_explained_by_noise_folds_as_the_running_mean() {
    let noise = noise();
    let rule = NoiseCheckRule::new(NoiseCheckParams::default());
    // σ при сигнале 0,2: √(1e-3·0,2 + 1e-4) ≈ 0,0173; отличия ≤ 1σ.
    let folded = fold(&rule, &cell(&noise, [0.21, 0.19, 0.215, 0.2], 0.2, 3.0));
    for (result, current) in folded.iter().zip([0.21f32, 0.19, 0.215, 0.2]) {
        assert_eq!(result.count, 4.0);
        let mean = (3.0 * 0.2 + f64::from(current)) / 4.0;
        assert!((f64::from(result.value) - mean).abs() < 1e-7, "{result:?}");
    }
}

#[test]
fn deviation_far_beyond_noise_drops_memory_and_returns_the_current_value_exactly() {
    let noise = noise();
    let rule = NoiseCheckRule::new(NoiseCheckParams::default());
    let currents = [0.61, 0.6, 0.63, 0.59];
    let folded = fold(&rule, &cell(&noise, currents, 0.2, 8.0));
    for (result, current) in folded.iter().zip(currents) {
        assert_eq!((result.value, result.count), (current, 1.0));
    }
}

#[test]
fn between_the_thresholds_memory_weight_falls_smoothly() {
    let noise = noise();
    let rule = NoiseCheckRule::new(NoiseCheckParams::default());
    let variance = (1e-3 * 0.2 + 1e-4) * (1.0 + 1.0 / 8.0);
    // Средний квадрат отличия 9σ²: между s² = 4 и (2s)² = 16 — частичная надёжность.
    let offset = (9.0f64 * variance).sqrt() as f32;
    let folded = fold(&rule, &cell(&noise, [0.2 + offset; 4], 0.2, 8.0));
    let expected_rho = reliability(9.0, 2.0);
    assert!(expected_rho > 0.1 && expected_rho < 0.9, "{expected_rho}");
    for result in folded {
        assert!(
            (f64::from(result.count) - (expected_rho * 8.0 + 1.0)).abs() < 1e-4,
            "{result:?}"
        );
    }
    // Ступенька монотонна и непрерывна на краях.
    assert_eq!(reliability(4.0, 2.0), 1.0);
    assert_eq!(reliability(16.0, 2.0), 0.0);
    assert!(reliability(4.0001, 2.0) > 0.9999 && reliability(15.9999, 2.0) < 1e-4);
    assert!(reliability(8.0, 2.0) > reliability(10.0, 2.0));
}

#[test]
fn saturated_or_absent_history_takes_the_current_value_while_the_rest_of_the_cell_folds() {
    let noise = noise();
    let rule = NoiseCheckRule::new(NoiseCheckParams::default());
    let mut cell = cell(&noise, [0.2; 4], 0.2, 3.0);
    if let Some(sample) = &mut cell.samples[1] {
        sample.history = Some(WarpedHistory {
            saturation: SensorSaturation::Saturated,
            ..history(0.9, 3.0)
        });
    }
    if let Some(sample) = &mut cell.samples[2] {
        sample.history = None;
    }
    if let Some(sample) = &mut cell.samples[3] {
        sample.current_clip = SampleClip::AtOrAboveClip;
    }
    let folded = fold(&rule, &cell);
    assert_eq!(folded[0].count, 4.0);
    for untrusted in &folded[1..] {
        assert_eq!((untrusted.value, untrusted.count), (0.2, 1.0));
    }
}

#[test]
fn shadow_multiplier_makes_dark_cells_stricter_without_touching_bright_ones() {
    let noise = noise();
    let stricter_shadows = NoiseCheckRule::new(NoiseCheckParams {
        shadow_strictness: ShadowStrictness::new(0.5).unwrap(),
        ..NoiseCheckParams::default()
    });
    let plain = NoiseCheckRule::new(NoiseCheckParams::default());
    // Отличие ≈ 1,8σ: плоское правило принимает полностью, строгие тени (s = 1) — почти не принимают.
    let at = |signal: f32| {
        let sigma = ((1e-3 * f64::from(signal) + 1e-4) * (1.0 + 1.0 / 8.0)).sqrt();
        cell(&noise, [signal + (1.8 * sigma) as f32; 4], signal, 8.0)
    };
    let dark = at(0.0005);
    assert_eq!(fold(&plain, &dark)[0].count, 9.0);
    assert!(fold(&stricter_shadows, &dark)[0].count < 3.0);
    let bright = at(0.5);
    assert_eq!(fold(&stricter_shadows, &bright)[0].count, 9.0);
}

#[test]
fn zero_strength_never_accumulates() {
    let noise = noise();
    let rule = NoiseCheckRule::new(NoiseCheckParams {
        strength: FoldStrength::new(0.0).unwrap(),
        ..NoiseCheckParams::default()
    });
    for result in fold(&rule, &cell(&noise, [0.2; 4], 0.2, 5.0)) {
        assert_eq!((result.value, result.count), (0.2, 1.0));
    }
}

#[test]
fn knobs_outside_their_ranges_are_refused_with_the_knob_named() {
    assert_eq!(FoldStrength::new(1.5).unwrap_err().knob, NoiseCheckKnob::Strength);
    assert_eq!(Strictness::new(f32::NAN).unwrap_err().knob, NoiseCheckKnob::Strictness);
    assert_eq!(
        ShadowStrictness::new(0.0).unwrap_err().knob,
        NoiseCheckKnob::ShadowStrictness
    );
    assert_eq!(ShadowLevel::new(0.5).unwrap_err().knob, NoiseCheckKnob::ShadowLevel);
    let defaults = NoiseCheckParams::default();
    assert_eq!(defaults.strictness.sigmas(), Strictness::RANGE.default);
    assert!(Strictness::RANGE.admits(defaults.strictness.sigmas()));
}

/// Плоскость 5×3 (нечётная): рамка по ячейкам обходит неполные ячейки и пишет каждый отсчёт.
#[test]
fn cell_driver_covers_odd_planes_and_matches_the_rule_per_sample() {
    let geometry =
        PlaneGeometry::new(PixelSize::new(5, 3), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Grbg).unwrap();
    let samples = geometry.sample_count();
    let mosaic = MosaicPlane::new(geometry, (0..samples).map(|index| 0.2 + 0.001 * index as f32).collect()).unwrap();
    let gains = GainPlane::unity(geometry);
    let memory = TemporalMemory::new(
        MosaicPlane::new(geometry, vec![0.2; samples]).unwrap(),
        CountPlane::new(geometry, vec![2.0; samples]).unwrap(),
        SaturationMap::unsaturated(geometry),
    )
    .unwrap();
    let params = TemporalParams {
        limit: AccumulationLimit::new(16.0).unwrap(),
        sampler: HistorySampler::Bilinear,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    };
    let decision = FrameDecision::Fold(FoldPlan {
        exposure_ratio: ExposureRatio::UNITY,
        alignment: FoldAlignment::AssumedStatic,
        noise: noise(),
        skipped_frames: 0,
    });
    let input = FrameInput {
        mosaic: &mosaic,
        gains: &gains,
        clip: &ClipPlane::uniform(geometry, ClipLevel::new(1.0).unwrap()),
    };
    let variant = super::super::TemporalVariant::NoiseModelCheck(NoiseCheckParams::default());
    let result = variant.run_frame(&decision, input, Some(&memory), &params).unwrap();
    // Отличия малы (≤ 0,014 при σ ≈ 0,017): всё сложилось, у каждого отсчёта 3 кадра.
    assert!(result.memory.counts().counts().iter().all(|count| *count == 3.0));
    for (output, current) in result.output.values().iter().zip(mosaic.values()) {
        let expected = (2.0 * 0.2 + f64::from(*current)) / 3.0;
        assert!((f64::from(*output) - expected).abs() < 1e-6);
    }
}

/// Правило, возвращающее итог не той формы.
struct WrongShape;

impl CellRule for WrongShape {
    type Error = InvalidSignal;

    fn fold_cell(&self, _cell: &CellContext<'_>) -> Result<CellFold, InvalidSignal> {
        Ok([None; 4])
    }
}

#[test]
fn cell_rule_with_the_wrong_shape_is_an_error_not_a_silent_gap() {
    let geometry = geometry();
    let mosaic = MosaicPlane::new(geometry, vec![0.1; 4]).unwrap();
    let gains = GainPlane::unity(geometry);
    let memory = TemporalMemory::new(
        mosaic.clone(),
        CountPlane::single_frame(geometry),
        SaturationMap::unsaturated(geometry),
    )
    .unwrap();
    let params = TemporalParams {
        limit: AccumulationLimit::new(4.0).unwrap(),
        sampler: HistorySampler::Nearest,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    };
    let decision = FrameDecision::Fold(FoldPlan {
        exposure_ratio: ExposureRatio::UNITY,
        alignment: FoldAlignment::AssumedStatic,
        noise: noise(),
        skipped_frames: 0,
    });
    let input = FrameInput {
        mosaic: &mosaic,
        gains: &gains,
        clip: &ClipPlane::uniform(geometry, ClipLevel::new(1.0).unwrap()),
    };
    let error =
        crate::cell_driver::run_frame_by_cells(&decision, input, Some(&memory), &params, &WrongShape).unwrap_err();
    assert!(matches!(
        error,
        crate::driver::DriverError::RuleBrokeInvariant {
            violation: RuleViolation::CellShapeMismatch,
            ..
        }
    ));
}
