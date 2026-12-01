use std::cell::RefCell;
use std::convert::Infallible;
use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::geometry::PixelSize;
use camera_motion::{PixelDistance, TargetToReference};
use noise_model::{ChannelNoise, InvalidSignal, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::alignment::PlaneTransform;
use crate::ledger::RestartReason;
use crate::noise_thresholds::{NoiseThresholds, SampleNoise};
use crate::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use crate::plane::{BayerLayout, PlaneOrigin};
use crate::rule::NeighbourStep;

/// Тестовое правило: честное среднее кадров (история весит `count`); насыщенную историю не берёт.
struct RunningMean;

impl TemporalRule for RunningMean {
    type Error = Infallible;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, Infallible> {
        Ok(match sample.history {
            Some(history) if history.saturation == SensorSaturation::Unsaturated => {
                let count = (history.count + 1.0).min(sample.limit.frames());
                let history_weight = count - 1.0;
                FoldedSample {
                    value: (sample.current + history.value * history_weight) / count,
                    count,
                }
            }
            _ => FoldedSample {
                value: sample.current,
                count: 1.0,
            },
        })
    }
}

/// Правило, которое не должно вызываться.
struct NeverCalled;

impl TemporalRule for NeverCalled {
    type Error = Infallible;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, Infallible> {
        panic!("правило не зовут при начале памяти: ({}, {})", sample.x, sample.y)
    }
}

/// Правило, возвращающее заданное число кадров (для проверки инварианта рамки).
struct FixedCount(f32);

impl TemporalRule for FixedCount {
    type Error = Infallible;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, Infallible> {
        Ok(FoldedSample {
            value: sample.current,
            count: self.0,
        })
    }
}

/// Что правило увидело в отсчёте.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    x: u32,
    y: u32,
    neighbours: usize,
    left_neighbour: Option<f32>,
    gain: f64,
    variance: f64,
    history_variance: Option<f64>,
    current_clip: SampleClip,
    current_saturation: SensorSaturation,
    history: Option<WarpedHistory>,
}

/// Правило, записывающее контекст.
#[derive(Default)]
struct Recorder(RefCell<Vec<Seen>>);

impl TemporalRule for Recorder {
    type Error = InvalidSignal;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, InvalidSignal> {
        self.0.borrow_mut().push(Seen {
            x: sample.x,
            y: sample.y,
            neighbours: sample.neighbours.available().count(),
            left_neighbour: sample.neighbours.at(NeighbourStep::Before, NeighbourStep::Same),
            gain: sample.gain.value(),
            variance: sample.noise_variance_at(sample.current)?.value(),
            history_variance: sample.history_noise_variance()?.map(|variance| variance.value()),
            current_clip: sample.current_clip,
            current_saturation: sample.current_saturation,
            history: sample.history,
        });
        Ok(FoldedSample {
            value: sample.current,
            count: 1.0,
        })
    }
}

fn geometry() -> PlaneGeometry {
    PlaneGeometry::new(PixelSize::new(8, 6), PlaneOrigin { left: 1, top: 0 }, BayerLayout::Rggb).unwrap()
}

fn values(value_at: impl Fn(u32, u32) -> f32) -> Vec<f32> {
    (0..6)
        .flat_map(|y| (0..8).map(move |x| (x, y)))
        .map(|(x, y)| value_at(x, y))
        .collect()
}

fn plane(value_at: impl Fn(u32, u32) -> f32) -> MosaicPlane {
    MosaicPlane::new(geometry(), values(value_at)).unwrap()
}

fn gains(gain_at: impl Fn(u32, u32) -> f32) -> GainPlane {
    GainPlane::new(geometry(), &values(gain_at)).unwrap()
}

fn noise_model() -> NoiseModel {
    NoiseModel::from_channels([
        ChannelNoise { shot: 4e-3, read: 1e-5 },
        ChannelNoise { shot: 5e-3, read: 2e-5 },
        ChannelNoise { shot: 6e-3, read: 3e-5 },
        ChannelNoise { shot: 7e-3, read: 4e-5 },
    ])
    .unwrap()
}

fn sample_noise() -> SampleNoise {
    match NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model: noise_model(),
        provenance: NoiseModelProvenance::PhoneProfile,
    }) {
        NoiseThresholds::Ready(noise) => noise,
        NoiseThresholds::Unavailable(reason) => panic!("{reason:?}"),
    }
}

fn params(limit: f32, sampler: HistorySampler) -> TemporalParams {
    TemporalParams {
        limit: AccumulationLimit::new(limit).unwrap(),
        sampler,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    }
}

fn ratio(value: f64) -> ExposureRatio {
    let reference = ExposureProduct::from_result(Duration::from_millis(10), 100).unwrap();
    let current = reference.scaled_by_ev(value.log2()).unwrap();
    ExposureRatio::between(current, reference).unwrap()
}

fn fold_plan(exposure_ratio: ExposureRatio, alignment: FoldAlignment) -> FrameDecision {
    FrameDecision::Fold(FoldPlan {
        exposure_ratio,
        alignment,
        noise: sample_noise(),
        skipped_frames: 0,
    })
}

/// Память из линейных значений, одного числа кадров и без насыщения.
fn memory_of(linear: MosaicPlane, count: f32) -> TemporalMemory {
    let counts = CountPlane::new(geometry(), vec![count; geometry().sample_count()]).unwrap();
    TemporalMemory::new(linear, counts, SaturationMap::unsaturated(geometry())).unwrap()
}

fn clip() -> ClipLevel {
    ClipLevel::new(4.0).unwrap()
}

/// Плоскость обрезки тестов: один уровень `clip()` (по геометрии мозаики).
fn clip_plane(mosaic: &MosaicPlane) -> &'static ClipPlane {
    Box::leak(Box::new(ClipPlane::uniform(*mosaic.geometry(), clip())))
}

fn input<'a>(mosaic: &'a MosaicPlane, gains: &'a GainPlane) -> FrameInput<'a> {
    FrameInput {
        mosaic,
        gains,
        clip: clip_plane(mosaic),
    }
}

fn assert_close(actual: &[f32], expected: impl Fn(usize) -> f32, what: &str) {
    for (index, value) in actual.iter().enumerate() {
        assert!(
            (value - expected(index)).abs() < 1e-6,
            "{what} [{index}]: {value} против {}",
            expected(index)
        );
    }
}

#[test]
fn restart_output_is_the_input_bit_for_bit_and_memory_is_linear() {
    let mosaic = plane(|x, y| match (x + y) % 4 {
        0 => -0.0,
        1 => -0.0123 * x as f32,
        2 => 0.7 + y as f32 * 0.01,
        _ => 1.0,
    });
    let frame_gains = gains(|x, _| 1.0 + 0.25 * x as f32);
    let stale = memory_of(plane(|_, _| 0.5), 4.0);
    let decision = FrameDecision::Restart(RestartReason::FirstFrame);
    let result = run_frame(
        &decision,
        input(&mosaic, &frame_gains),
        Some(&stale),
        &params(8.0, HistorySampler::Bilinear),
        &NeverCalled,
    )
    .unwrap();
    let bits = |values: &[f32]| values.iter().map(|value| value.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(result.output.values()), bits(mosaic.values()));
    // Память — вход / g (r = 1 после начала).
    assert_close(
        result.memory.linear_values().values(),
        |index| mosaic.values()[index] / (1.0 + 0.25 * (index % 8) as f32),
        "память",
    );
    assert!(result.memory.counts().counts().iter().all(|count| *count == 1.0));
}

#[test]
fn fold_reaches_output_and_counts_and_stores_memory_in_linear_reference_units() {
    // Память 0,1 (линейно, опорная экспозиция); g = 1,5, экспозиция ×2: история в плоскости — 0,3.
    let memory = memory_of(plane(|_, _| 0.1), 1.0);
    let mosaic = plane(|_, _| 0.5);
    let frame_gains = gains(|_, _| 1.5);
    let decision = fold_plan(ratio(2.0), FoldAlignment::AssumedStatic);
    let result = run_frame(
        &decision,
        input(&mosaic, &frame_gains),
        Some(&memory),
        &params(8.0, HistorySampler::Bilinear),
        &RunningMean,
    )
    .unwrap();
    // (0,5 + 0,3) / 2 = 0,4 в плоскости; в памяти 0,4 / (1,5 · 2).
    assert_close(result.output.values(), |_| 0.4, "выход");
    assert_close(result.memory.linear_values().values(), |_| 0.4 / 3.0, "память");
    assert!(result.memory.counts().counts().iter().all(|count| *count == 2.0));
}

#[test]
fn white_balance_change_on_a_static_scene_folds_without_ghost_and_keeps_linear_memory() {
    // Сцена в линейных единицах; баланс красного и синего меняется от кадра к кадру.
    let scene = |x: u32, y: u32| 0.05 + 0.01 * x as f32 + 0.02 * y as f32;
    let balance = |red: f32, blue: f32| {
        move |x: u32, y: u32| match geometry().colour_at(x, y) {
            crate::plane::MosaicColour::Red => red,
            crate::plane::MosaicColour::Blue => blue,
            _ => 1.0,
        }
    };
    let first_gains = gains(balance(2.0, 1.6));
    let first = plane(|x, y| scene(x, y) * balance(2.0, 1.6)(x, y));
    let limits = params(8.0, HistorySampler::Bilinear);
    let restart = FrameDecision::Restart(RestartReason::FirstFrame);
    let started = run_frame(&restart, input(&first, &first_gains), None, &limits, &NeverCalled).unwrap();

    let second_gains = gains(balance(2.4, 1.3));
    let second = plane(|x, y| scene(x, y) * balance(2.4, 1.3)(x, y));
    let decision = fold_plan(ExposureRatio::UNITY, FoldAlignment::AssumedStatic);
    let folded = run_frame(
        &decision,
        input(&second, &second_gains),
        Some(&started.memory),
        &limits,
        &RunningMean,
    )
    .unwrap();
    // Призрака нет: среднее неподвижной сцены — сам текущий кадр с ЕГО балансом.
    assert_close(folded.output.values(), |index| second.values()[index], "выход");
    // Память в линейных единицах не изменилась: это та же сцена.
    let linear_scene = values(scene);
    assert_close(
        started.memory.linear_values().values(),
        |index| linear_scene[index],
        "память после начала",
    );
    assert_close(
        folded.memory.linear_values().values(),
        |index| linear_scene[index],
        "память после сложения",
    );
    assert!(folded.memory.counts().counts().iter().all(|count| *count == 2.0));
}

#[test]
fn clipped_memory_scaled_to_a_shorter_exposure_stays_untrustworthy() {
    // Кадр начала: отсчёт (2, 2) насыщен (линейно 1,0 при g = 1), остальное 0,4.
    let first = plane(|x, y| if (x, y) == (2, 2) { 1.0 } else { 0.4 });
    let unity = GainPlane::unity(geometry());
    let limits = params(8.0, HistorySampler::Nearest);
    let restart = FrameDecision::Restart(RestartReason::FirstFrame);
    let started = run_frame(&restart, input(&first, &unity), None, &limits, &NeverCalled).unwrap();
    assert_eq!(
        started.memory.saturation().saturation(2, 2),
        SensorSaturation::Saturated
    );
    assert_eq!(
        started.memory.saturation().saturation(3, 3),
        SensorSaturation::Unsaturated
    );

    // Следующий кадр вчетверо короче: память 1,0 · 0,25 = 0,25 — по значению «честная».
    let second = plane(|_, _| 0.1);
    let recorder = Recorder::default();
    let decision = fold_plan(ratio(0.25), FoldAlignment::AssumedStatic);
    run_frame(
        &decision,
        input(&second, &unity),
        Some(&started.memory),
        &limits,
        &recorder,
    )
    .unwrap();
    let seen = recorder.0.borrow();
    let history_at = |x, y| {
        seen.iter()
            .find(|sample| (sample.x, sample.y) == (x, y))
            .unwrap()
            .history
            .unwrap()
    };
    let clipped = history_at(2, 2);
    assert!((clipped.value - 0.25).abs() < 1e-6);
    assert_eq!(clipped.saturation, SensorSaturation::Saturated);
    assert_eq!(history_at(3, 3).saturation, SensorSaturation::Unsaturated);
}

#[test]
fn high_gain_sample_is_sensor_saturated_below_the_plane_clip() {
    // g = 3: линейный сигнал 1,0 — это плоскость 3,0, ниже обрезки плоскости 4,0.
    let memory = memory_of(plane(|_, _| 0.2), 1.0);
    let mosaic = plane(|x, y| if (x, y) == (1, 1) { 3.0 } else { 0.6 });
    let frame_gains = gains(|_, _| 3.0);
    let recorder = Recorder::default();
    let decision = fold_plan(ExposureRatio::UNITY, FoldAlignment::AssumedStatic);
    let result = run_frame(
        &decision,
        input(&mosaic, &frame_gains),
        Some(&memory),
        &params(8.0, HistorySampler::Bilinear),
        &recorder,
    )
    .unwrap();
    let seen = recorder.0.borrow();
    let at = |x, y| {
        seen.iter()
            .find(|sample| (sample.x, sample.y) == (x, y))
            .unwrap()
            .clone()
    };
    assert_eq!(at(1, 1).current_clip, SampleClip::BelowClip);
    assert_eq!(at(1, 1).current_saturation, SensorSaturation::Saturated);
    assert_eq!(at(0, 0).current_saturation, SensorSaturation::Unsaturated);
    // Записанная память отсчёта помечена.
    assert_eq!(result.memory.saturation().saturation(1, 1), SensorSaturation::Saturated);
}

#[test]
fn repeated_folds_converge_to_the_static_mean_and_stop_at_the_limit() {
    let unity = GainPlane::unity(geometry());
    let mut memory = memory_of(plane(|_, _| 0.4), 1.0);
    let decision = fold_plan(ExposureRatio::UNITY, FoldAlignment::AssumedStatic);
    // Память 0,4, затем 0,0 четыре раза при пределе 3.
    for _ in 0..4 {
        let mosaic = plane(|_, _| 0.0);
        memory = run_frame(
            &decision,
            input(&mosaic, &unity),
            Some(&memory),
            &params(3.0, HistorySampler::Nearest),
            &RunningMean,
        )
        .unwrap()
        .memory;
    }
    assert!(memory.counts().counts().iter().all(|count| *count == 3.0));
    // 0,4 → 0,2 (2 кадра) → 0,1333 (3) → 0,0889 → 0,0593: вес истории 2/3 после предела.
    let expected = 0.4f32 / 2.0 * (2.0 / 3.0) * (2.0 / 3.0) * (2.0 / 3.0);
    assert!((memory.linear_values().value(3, 3) - expected).abs() < 1e-6);
}

#[test]
fn moved_memory_out_of_frame_gives_the_rule_no_history() {
    let memory = memory_of(plane(|_, _| 0.9), 2.0);
    let mosaic = plane(|_, _| 0.1);
    let unity = GainPlane::unity(geometry());
    // Точка цели была на 4 пикселя правее: последние 4 столбца памяти не имеют.
    let transform = PlaneTransform::from_buffer(&TargetToReference::translation(4.0, 0.0), geometry().origin());
    let decision = fold_plan(
        ExposureRatio::UNITY,
        FoldAlignment::Motion {
            transform,
            expected_error: PixelDistance(0.2),
        },
    );
    let result = run_frame(
        &decision,
        input(&mosaic, &unity),
        Some(&memory),
        &params(8.0, HistorySampler::Bilinear),
        &RunningMean,
    )
    .unwrap();
    for y in 0..6 {
        for x in 0..8 {
            let (value, count) = (result.output.value(x, y), result.memory.counts().count(x, y));
            if x < 4 {
                assert!(
                    (value - (0.1 + 0.9 * 2.0) / 3.0).abs() < 1e-6 && count == 3.0,
                    "({x}, {y})"
                );
            } else {
                assert_eq!((value, count), (0.1, 1.0), "({x}, {y})");
            }
        }
    }
}

#[test]
fn context_exposes_neighbours_gain_variances_and_clip_of_this_sample() {
    // Память 0,5 линейно, два кадра.
    let memory = memory_of(plane(|_, _| 0.5), 2.0);
    // Текущий кадр: отсчёт (5, 2) на обрезке плоскости, остальное — 0,3.
    let mosaic = plane(|x, y| if (x, y) == (5, 2) { 4.0 } else { 0.3 });
    let frame_gains = gains(|x, y| 1.0 + (y * 8 + x) as f32 * 0.01);
    let recorder = Recorder::default();
    // Множитель 2,5: линейно 0,5 · 2,5 = 1,25 — насыщение при текущей экспозиции.
    let decision = fold_plan(ratio(2.5), FoldAlignment::AssumedStatic);
    run_frame(
        &decision,
        input(&mosaic, &frame_gains),
        Some(&memory),
        &params(8.0, HistorySampler::Bilinear),
        &recorder,
    )
    .unwrap();
    let seen = recorder.0.borrow();
    assert_eq!(seen.len(), 48);
    let at = |x, y| {
        seen.iter()
            .find(|sample| (sample.x, sample.y) == (x, y))
            .unwrap()
            .clone()
    };
    // Угол: соседей своего цвета 2×2 (сам и три), слева никого.
    assert_eq!((at(0, 0).neighbours, at(0, 0).left_neighbour), (4, None));
    // Внутри: все девять, слева — отсчёт на 2 пикселя левее.
    assert_eq!((at(3, 3).neighbours, at(3, 3).left_neighbour), (9, Some(0.3)));
    // Усиление и дисперсия — этого отсчёта; канал — квадрата БУФЕРА (угол плоскости x = 1).
    let gain = f64::from(1.0 + 27.0 * 0.01f32);
    assert_eq!(at(3, 3).gain, gain);
    let variance_at = |value: f32| {
        noise_model()
            .variance_after_gain(
                noise_model::QuadPosition::of_sample(3 + 1, 3),
                noise_model::NormalizedSignal::new(f64::from(value)).unwrap(),
                noise_model::AppliedGain::new(gain).unwrap(),
            )
            .value()
    };
    assert_eq!(at(3, 3).variance, variance_at(0.3));
    // История в плоскости — m · g · r; её дисперсия — модель при этом значении / число кадров.
    let history = at(3, 3).history.unwrap();
    assert!((f64::from(history.value) - 0.5 * gain * 2.5).abs() < 1e-5);
    assert_eq!(at(3, 3).history_variance, Some(variance_at(history.value) / 2.0));
    assert_eq!(history.saturation, SensorSaturation::Saturated);
    assert_eq!(history.clip, SampleClip::BelowClip);
    assert_eq!(at(5, 2).current_clip, SampleClip::AtOrAboveClip);
    assert_eq!(at(3, 3).current_clip, SampleClip::BelowClip);
}

#[test]
fn rule_breaking_the_count_invariant_is_an_error_with_coordinates() {
    let memory = memory_of(plane(|_, _| 0.5), 1.0);
    let mosaic = plane(|_, _| 0.5);
    let unity = GainPlane::unity(geometry());
    let decision = fold_plan(ExposureRatio::UNITY, FoldAlignment::AssumedStatic);
    for count in [0.0, 9.0, f32::NAN] {
        let error = run_frame(
            &decision,
            input(&mosaic, &unity),
            Some(&memory),
            &params(8.0, HistorySampler::Bilinear),
            &FixedCount(count),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                DriverError::RuleBrokeInvariant {
                    x: 0,
                    y: 0,
                    violation: RuleViolation::CountOutsideLimit,
                    ..
                }
            ),
            "{count}: {error:?}"
        );
    }
}

#[test]
fn fold_without_memory_or_with_foreign_geometry_is_refused() {
    let mosaic = plane(|_, _| 0.5);
    let unity = GainPlane::unity(geometry());
    let frame = input(&mosaic, &unity);
    let decision = fold_plan(ExposureRatio::UNITY, FoldAlignment::AssumedStatic);
    let limits = params(8.0, HistorySampler::Bilinear);
    assert!(matches!(
        run_frame(&decision, frame, None, &limits, &RunningMean),
        Err(DriverError::MissingMemory)
    ));
    let other_geometry =
        PlaneGeometry::new(PixelSize::new(8, 6), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb).unwrap();
    let foreign = TemporalMemory::new(
        MosaicPlane::new(other_geometry, vec![0.0; 48]).unwrap(),
        CountPlane::single_frame(other_geometry),
        SaturationMap::unsaturated(other_geometry),
    )
    .unwrap();
    assert!(matches!(
        run_frame(&decision, frame, Some(&foreign), &limits, &RunningMean),
        Err(DriverError::Geometry(GeometryMismatch {
            part: FramePart::MemoryValues
        }))
    ));
    let foreign_gains = GainPlane::unity(other_geometry);
    let mismatched = FrameInput {
        gains: &foreign_gains,
        ..frame
    };
    assert!(matches!(
        run_frame(&decision, mismatched, None, &limits, &RunningMean),
        Err(DriverError::Geometry(GeometryMismatch { part: FramePart::Gains }))
    ));
    // Карта насыщения чужой геометрии не собирается в память.
    assert_eq!(
        TemporalMemory::new(
            MosaicPlane::new(geometry(), vec![0.0; 48]).unwrap(),
            CountPlane::single_frame(geometry()),
            SaturationMap::unsaturated(other_geometry),
        ),
        Err(GeometryMismatch {
            part: FramePart::MemorySaturation
        })
    );
}

#[test]
fn zero_or_negative_gain_is_a_distinguishable_plane_error() {
    for bad in [0.0, -1.0, f32::NAN] {
        let refused = GainPlane::new(geometry(), &values(|x, y| if (x, y) == (2, 1) { bad } else { 1.0 }));
        assert!(
            matches!(
                refused,
                Err(crate::plane::PlaneError::InvalidValue {
                    x: 2,
                    y: 1,
                    rule: crate::plane::PlaneValueRule::PositiveGain,
                    ..
                })
            ),
            "{bad}"
        );
    }
}

/// Обрезка своя у каждого отсчёта (основы тона в рабочем пространстве): одно и то же значение 1,2 в одной точке
/// честное, в другой — обрезано. Рамка спрашивает уровень у самого отсчёта — и для текущего значения, и для
/// истории, и для метки насыщения памяти.
#[test]
fn per_sample_clip_classifies_each_sample_by_its_own_level() {
    let mosaic = plane(|_, _| 1.2);
    let frame_gains = gains(|_, _| 2.0);
    // Левая половина обрезана на 1,2 (значение на уровне — обрезано), правая — на 1,8.
    let clip = ClipPlane::new(geometry(), &values(|x, _| if x < 4 { 1.2 } else { 1.8 })).unwrap();
    let frame = FrameInput {
        mosaic: &mosaic,
        gains: &frame_gains,
        clip: &clip,
    };
    let started = run_frame(
        &FrameDecision::Restart(RestartReason::FirstFrame),
        frame,
        None,
        &params(8.0, HistorySampler::Nearest),
        &NeverCalled,
    )
    .unwrap();
    for y in 0..6 {
        for x in 0..8 {
            let expected = if x < 4 {
                SensorSaturation::Saturated
            } else {
                SensorSaturation::Unsaturated
            };
            assert_eq!(started.memory.saturation().saturation(x, y), expected, "({x}, {y})");
        }
    }
    let recorder = Recorder::default();
    run_frame(
        &fold_plan(ExposureRatio::UNITY, FoldAlignment::AssumedStatic),
        frame,
        Some(&started.memory),
        &params(8.0, HistorySampler::Nearest),
        &recorder,
    )
    .unwrap();
    for seen in recorder.0.borrow().iter() {
        let expected = if seen.x < 4 {
            SampleClip::AtOrAboveClip
        } else {
            SampleClip::BelowClip
        };
        assert_eq!(seen.current_clip, expected, "({}, {})", seen.x, seen.y);
        assert_eq!(seen.history.map(|history| history.clip), Some(expected));
    }
}

#[test]
fn clip_plane_refuses_non_positive_levels_and_foreign_geometry() {
    let refused = ClipPlane::new(geometry(), &values(|x, y| if (x, y) == (3, 2) { 0.0 } else { 1.0 }));
    assert!(matches!(
        refused,
        Err(crate::plane::PlaneError::InvalidValue {
            x: 3,
            y: 2,
            rule: crate::plane::PlaneValueRule::PositiveClipLevel,
            ..
        })
    ));
    let mosaic = plane(|_, _| 0.1);
    let frame_gains = gains(|_, _| 1.0);
    let other = PlaneGeometry::new(PixelSize::new(4, 4), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb).unwrap();
    let foreign = ClipPlane::uniform(other, clip());
    let frame = FrameInput {
        mosaic: &mosaic,
        gains: &frame_gains,
        clip: &foreign,
    };
    assert!(matches!(
        run_frame(
            &FrameDecision::Restart(RestartReason::FirstFrame),
            frame,
            None,
            &params(8.0, HistorySampler::Nearest),
            &NeverCalled
        ),
        Err(DriverError::Geometry(GeometryMismatch { part: FramePart::Clip }))
    ));
}
