use camera_contract::geometry::PixelSize;
use noise_model::{AppliedGain, ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::clip::{ClipLevel, SampleClip, SaturationLevel, SensorSaturation};
use crate::driver::FrameInput;
use crate::exposure::ExposureRatio;
use crate::ledger::{FoldAlignment, FoldPlan, FrameDecision};
use crate::memory::{SaturationMap, TemporalMemory};
use crate::noise_thresholds::{NoiseThresholds, SampleNoise};
use crate::params::{AccumulationLimit, AlignmentTolerance, HistorySampler, TemporalParams};
use crate::plane::{BayerLayout, ClipPlane, CountPlane, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};
use crate::rule::{NeighbourStep, SameColourNeighbourhood, WarpedHistory};

/// Шум с заметным шумом чтения: σ² = 1e-3·y + 1e-4 (σ = 0,01 у чёрного, ≈ 0,0173 при 0,2).
fn noise_with(read: f64) -> SampleNoise {
    let model = NoiseModel::from_channels([ChannelNoise { shot: 1e-3, read }; 4]).unwrap();
    match NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    }) {
        NoiseThresholds::Ready(noise) => noise,
        NoiseThresholds::Unavailable(reason) => panic!("{reason:?}"),
    }
}

fn noise() -> SampleNoise {
    noise_with(1e-4)
}

fn sigma_at(value: f64) -> f64 {
    (1e-3 * value.max(0.0) + 1e-4).sqrt()
}

fn history(value: f32, count: f32) -> WarpedHistory {
    WarpedHistory {
        value,
        count,
        clip: SampleClip::BelowClip,
        saturation: SensorSaturation::Unsaturated,
    }
}

/// Отсчёт с текущим `current`, соседями `neighbours` (`[строка][столбец]`, `None` — за краем) и историей.
fn sample<'a>(
    noise: &'a SampleNoise,
    current: f32,
    neighbours: [[Option<f32>; 3]; 3],
    history: Option<WarpedHistory>,
) -> SampleContext<'a> {
    let geometry =
        PlaneGeometry::new(PixelSize::new(8, 8), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb).unwrap();
    let slot = |step: NeighbourStep| match step {
        NeighbourStep::Before => 0,
        NeighbourStep::Same => 1,
        NeighbourStep::After => 2,
    };
    SampleContext {
        x: 2,
        y: 2,
        colour: geometry.colour_at(2, 2),
        quad: geometry.quad_position(2, 2),
        current,
        gain: AppliedGain::UNITY,
        current_clip: SampleClip::BelowClip,
        current_saturation: SensorSaturation::Unsaturated,
        neighbours: SameColourNeighbourhood::from_lookup(|column, row| neighbours[slot(row)][slot(column)]),
        history,
        exposure_ratio: ExposureRatio::UNITY,
        alignment: FoldAlignment::AssumedStatic,
        limit: AccumulationLimit::new(16.0).unwrap(),
        noise,
    }
}

/// Ровная окрестность: все девять соседей (и сам отсчёт) — `value`.
fn flat(value: f32) -> [[Option<f32>; 3]; 3] {
    [[Some(value); 3]; 3]
}

fn rule() -> NeighbourhoodClampRule {
    NeighbourhoodClampRule::new(ClampParams::default())
}

#[test]
fn history_inside_the_box_folds_as_the_running_mean() {
    let noise = noise();
    // σ_шум(0,2) ≈ 0,0173, коробка ±1,25σ ≈ ±0,0216; история на 0,01 выше — внутри.
    let folded = rule()
        .fold(&sample(&noise, 0.2, flat(0.2), Some(history(0.21, 3.0))))
        .unwrap();
    assert_eq!(folded.count, 4.0);
    assert!(
        (f64::from(folded.value) - (3.0 * 0.21 + 0.2) / 4.0).abs() < 1e-7,
        "{folded:?}"
    );
}

#[test]
fn history_far_outside_the_box_is_clamped_and_its_count_dropped_to_the_current_value() {
    let noise = noise();
    let folded = rule()
        .fold(&sample(&noise, 0.3, flat(0.3), Some(history(0.8, 8.0))))
        .unwrap();
    assert_eq!((folded.value, folded.count), (0.3, 1.0));
}

#[test]
fn moderate_clamp_keeps_part_of_the_count_and_folds_the_clamped_value() {
    let noise = noise();
    let sigma = sigma_at(0.2);
    // Зажим сдвигает память на 1,5σ: между порогом 1σ и 2σ — частичная надёжность.
    let above = 0.2 + (1.25 + 1.5) * sigma;
    let context = sample(&noise, 0.2, flat(0.2), Some(history(above as f32, 8.0)));
    let neighbourhood = rule().neighbourhood_box(&context).unwrap();
    assert!((neighbourhood.high - (0.2 + 1.25 * sigma)).abs() < 1e-6);
    let folded = rule().fold(&context).unwrap();
    let rho = reliability(1.5 * 1.5, 1.0);
    assert!(rho > 0.1 && rho < 0.9, "{rho}");
    let count = rho * 8.0 + 1.0;
    assert!((f64::from(folded.count) - count).abs() < 1e-3, "{folded:?}");
    let expected = 0.2 + (neighbourhood.high - 0.2) * (count - 1.0) / count;
    assert!(
        (f64::from(folded.value) - expected).abs() < 1e-5,
        "{folded:?} {expected}"
    );
}

#[test]
fn spread_never_falls_below_the_noise_model_and_widens_on_texture() {
    let noise = noise();
    // Ровная окрестность (разброс 0): опорный разброс — шум модели при μ, а не ноль.
    let flat_box = rule().neighbourhood_box(&sample(&noise, 0.2, flat(0.2), None)).unwrap();
    assert!((flat_box.sigma - sigma_at(0.2)).abs() < 1e-7, "{flat_box:?}");
    // Фактура: разброс соседей больше шума — коробка по нему.
    let textured = [
        [Some(0.1), Some(0.3), Some(0.1)],
        [Some(0.3), Some(0.2), Some(0.3)],
        [Some(0.1), Some(0.3), Some(0.1)],
    ];
    let texture_box = rule().neighbourhood_box(&sample(&noise, 0.2, textured, None)).unwrap();
    let values = [0.1f64, 0.3, 0.1, 0.3, 0.2, 0.3, 0.1, 0.3, 0.1];
    let mean = values.iter().sum::<f64>() / 9.0;
    let spread = (values.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / 8.0).sqrt();
    assert!((texture_box.mean - mean).abs() < 1e-7);
    assert!((texture_box.sigma - spread).abs() < 1e-6, "{texture_box:?} {spread}");
}

#[test]
fn frame_edge_uses_only_the_neighbours_inside_the_frame() {
    let noise = noise();
    // Угол: внутри только 4 соседа (сам отсчёт, справа, снизу, по диагонали).
    let corner = [
        [None, None, None],
        [None, Some(0.2), Some(0.24)],
        [None, Some(0.22), Some(0.26)],
    ];
    let neighbourhood = rule().neighbourhood_box(&sample(&noise, 0.2, corner, None)).unwrap();
    assert!((neighbourhood.mean - 0.23).abs() < 1e-7, "{neighbourhood:?}");
    // Разброс четырёх: Σ(v − 0,23)² / 3.
    let spread = ((0.03f64.powi(2) + 0.01f64.powi(2) + 0.01f64.powi(2) + 0.03f64.powi(2)) / 3.0).sqrt();
    assert!((neighbourhood.sigma - spread.max(sigma_at(0.23))).abs() < 1e-6);
}

#[test]
fn negative_values_near_black_stay_negative() {
    let noise = noise();
    // У чёрного: σ = 0,01, коробка ниже нуля. История −0,012, текущее −0,004 — внутри коробки.
    let neighbourhood = flat(-0.004);
    let folded = rule()
        .fold(&sample(&noise, -0.004, neighbourhood, Some(history(-0.012, 3.0))))
        .unwrap();
    assert_eq!(folded.count, 4.0);
    assert!((f64::from(folded.value) - (3.0 * -0.012 + -0.004) / 4.0).abs() < 1e-8);
    assert!(folded.value < 0.0);
}

#[test]
fn untrusted_or_absent_history_takes_the_current_value() {
    let noise = noise();
    let saturated = WarpedHistory {
        saturation: SensorSaturation::Saturated,
        ..history(0.2, 3.0)
    };
    let mut clipped_current = sample(&noise, 0.2, flat(0.2), Some(history(0.2, 3.0)));
    clipped_current.current_clip = SampleClip::AtOrAboveClip;
    for context in [
        sample(&noise, 0.2, flat(0.2), None),
        sample(&noise, 0.2, flat(0.2), Some(saturated)),
        clipped_current,
    ] {
        let folded = rule().fold(&context).unwrap();
        assert_eq!((folded.value, folded.count), (0.2, 1.0));
    }
}

#[test]
fn zero_strength_never_accumulates_and_zero_spread_rejects_any_move() {
    let noise = noise();
    let weak = NeighbourhoodClampRule::new(ClampParams {
        strength: ClampStrength::new(0.0).unwrap(),
        ..ClampParams::default()
    });
    let folded = weak
        .fold(&sample(&noise, 0.2, flat(0.2), Some(history(0.2, 5.0))))
        .unwrap();
    assert_eq!((folded.value, folded.count), (0.2, 1.0));
    // Модель без шума чтения, ровная окрестность у нуля: σ = 0, коробка — точка. Совпавшая память копится, любая
    // другая — отброшена (а не деление на ноль).
    let silent = noise_with(0.0);
    let same = rule()
        .fold(&sample(&silent, 0.0, flat(0.0), Some(history(0.0, 2.0))))
        .unwrap();
    assert_eq!((same.value, same.count), (0.0, 3.0));
    let other = rule()
        .fold(&sample(&silent, 0.0, flat(0.0), Some(history(1e-6, 2.0))))
        .unwrap();
    assert_eq!((other.value, other.count), (0.0, 1.0));
}

#[test]
fn shadow_multiplier_narrows_the_box_in_shadows_only() {
    let noise = noise();
    let strict_shadows = NeighbourhoodClampRule::new(ClampParams {
        shadow_box_width: ShadowBoxWidth::new(0.5).unwrap(),
        ..ClampParams::default()
    });
    let dark = sample(&noise, 0.0005, flat(0.0005), None);
    let bright = sample(&noise, 0.5, flat(0.5), None);
    let width = |rule: &NeighbourhoodClampRule, context: &SampleContext<'_>| {
        let neighbourhood = rule.neighbourhood_box(context).unwrap();
        (neighbourhood.high - neighbourhood.mean) / neighbourhood.sigma
    };
    // У чёрного (0,0005 / 0,02 = 2,5 % уровня теней): множитель почти целиком.
    let expected_dark = 1.25 * (0.5 + 0.5 * 0.025);
    assert!((width(&strict_shadows, &dark) - expected_dark).abs() < 1e-6);
    assert!((width(&strict_shadows, &bright) - 1.25).abs() < 1e-9);
    assert!((width(&rule(), &dark) - 1.25).abs() < 1e-9);
}

#[test]
fn knobs_outside_their_ranges_are_refused_with_the_knob_named() {
    assert_eq!(ClampStrength::new(1.5).unwrap_err().knob, ClampKnob::Strength);
    assert_eq!(BoxWidth::new(f32::NAN).unwrap_err().knob, ClampKnob::BoxWidth);
    assert_eq!(
        CountDropThreshold::new(0.0).unwrap_err().knob,
        ClampKnob::CountDropThreshold
    );
    assert_eq!(ShadowBoxWidth::new(5.0).unwrap_err().knob, ClampKnob::ShadowBoxWidth);
    assert_eq!(ClampShadowLevel::new(0.5).unwrap_err().knob, ClampKnob::ShadowLevel);
    let defaults = ClampParams::default();
    assert_eq!(defaults.box_width.sigmas(), BoxWidth::RANGE.default);
    assert!(BoxWidth::RANGE.admits(defaults.box_width.sigmas()));
}

/// Через вариант семейства на нечётной плоскости 5×3: рамка по отсчётам зовёт правило у каждого отсчёта с его
/// окрестностью; ровная память — всё сложилось, а отсчёт с выбросом памяти отброшен.
#[test]
fn variant_runs_the_rule_on_every_sample_of_an_odd_plane() {
    let geometry =
        PlaneGeometry::new(PixelSize::new(5, 3), PlaneOrigin { left: 1, top: 0 }, BayerLayout::Bggr).unwrap();
    let samples = geometry.sample_count();
    let mosaic = MosaicPlane::new(geometry, (0..samples).map(|index| 0.2 + 0.001 * index as f32).collect()).unwrap();
    let mut memory_values = vec![0.2; samples];
    memory_values[7] = 0.9;
    let memory = TemporalMemory::new(
        MosaicPlane::new(geometry, memory_values).unwrap(),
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
    let gains = GainPlane::unity(geometry);
    let clip = ClipPlane::uniform(geometry, ClipLevel::new(1.0).unwrap());
    let input = FrameInput {
        mosaic: &mosaic,
        gains: &gains,
        clip: &clip,
    };
    let variant = super::super::TemporalVariant::NeighbourhoodClamp(ClampParams::default());
    let result = variant.run_frame(&decision, input, Some(&memory), &params).unwrap();
    for (index, (count, (output, current))) in result
        .memory
        .counts()
        .counts()
        .iter()
        .zip(result.output.values().iter().zip(mosaic.values()))
        .enumerate()
    {
        if index == 7 {
            assert_eq!((*count, *output), (1.0, *current), "выброс памяти отброшен");
        } else {
            assert_eq!(*count, 3.0, "[{index}]");
            let expected = (2.0 * 0.2 + f64::from(*current)) / 3.0;
            assert!((f64::from(*output) - expected).abs() < 1e-6, "[{index}]");
        }
    }
}
