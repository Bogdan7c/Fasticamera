//! Учёт памяти и рамка сложения вместе, только через публичный API (так их увидят кандидаты и
//! GPU-crate): смена экспозиции на неподвижной сцене не даёт ни призрака, ни лишнего сброса.

// Вспомогательные функции вне `#[test]` clippy.toml не покрывает; падение здесь — провал теста.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::convert::Infallible;
use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::CameraId;
use camera_motion::{StreamEpoch, StreamKey};
use denoise_model::{
    AccumulationLimit, AlignmentTolerance, AlignmentUse, BayerLayout, ClipLevel, ClipPlane, FoldedSample,
    FrameAlignment, FrameDecision, FrameExposure, FrameFacts, FrameInput, GainPlane, HistorySampler, MemoryLedger,
    MosaicPlane, NoiseThresholds, PlaneGeometry, PlaneOrigin, RestartKind, SampleContext, SaturationLevel,
    TemporalMemory, TemporalParams, TemporalRule, run_frame,
};
use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

/// Честное среднее: история весит своё число кадров, предел — у параметров.
struct RunningMean;

impl TemporalRule for RunningMean {
    type Error = Infallible;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, Infallible> {
        Ok(match sample.history {
            None => FoldedSample {
                value: sample.current,
                count: 1.0,
            },
            Some(history) => {
                let count = (history.count + 1.0).min(sample.limit.frames());
                FoldedSample {
                    value: (sample.current + history.value * (count - 1.0)) / count,
                    count,
                }
            }
        })
    }
}

fn exposure(millis: u64, iso: u32) -> FrameExposure {
    FrameExposure::Known(ExposureProduct::from_result(Duration::from_millis(millis), iso).unwrap())
}

#[test]
fn exposure_steps_on_a_static_scene_fold_without_ghost_or_restart() {
    let geometry =
        PlaneGeometry::new(PixelSize::new(8, 6), PlaneOrigin { left: 1, top: 1 }, BayerLayout::Grbg).unwrap();
    let gains = GainPlane::unity(geometry);
    let clip = ClipPlane::uniform(geometry, ClipLevel::new(1.0).unwrap());
    let params = TemporalParams {
        limit: AccumulationLimit::new(8.0).unwrap(),
        sampler: HistorySampler::Bilinear,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    };
    let stream = StreamKey {
        camera: CameraId::new("0").unwrap(),
        epoch: StreamEpoch(1),
    };
    let model = NoiseModel::from_channels([ChannelNoise { shot: 4e-3, read: 1e-5 }; 4]).unwrap();
    let noise = NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    });
    let alignment = FrameAlignment::resolve(AlignmentUse::AssumeStatic, geometry.origin(), || {
        panic!("при допущении неподвижности движение не спрашивают")
    });
    // Сцена своя у каждого отсчёта; сигнал линеен по экспозиции: 10 мс → ×1, ISO ×2 → ×2, затем 5 мс → ×1.
    let scene =
        |x: u32, y: u32| 0.05 + 0.02 * x as f32 + 0.03 * y as f32 - if (x + y).is_multiple_of(5) { 0.06 } else { 0.0 };
    let frames = [
        (exposure(10, 100), 1.0f32),
        (exposure(10, 200), 2.0),
        (exposure(5, 200), 1.0),
    ];

    let mut ledger = MemoryLedger::new();
    let mut memory: Option<TemporalMemory> = None;
    for (sequence, (frame_exposure, brightness)) in frames.into_iter().enumerate() {
        let values: Vec<f32> = (0..6)
            .flat_map(|y| (0..8).map(move |x| scene(x, y) * brightness))
            .collect();
        let input = MosaicPlane::new(geometry, values).unwrap();
        let decision = ledger.decide(
            &FrameFacts {
                stream: &stream,
                sequence: FrameSequence(sequence as u64),
                noise: &noise,
                alignment: &alignment,
                exposure: frame_exposure,
            },
            params.alignment_tolerance,
        );
        assert_eq!(
            matches!(decision, FrameDecision::Fold(_)),
            sequence > 0,
            "кадр {sequence}"
        );
        let frame = FrameInput {
            mosaic: &input,
            gains: &gains,
            clip: &clip,
        };
        let result = run_frame(&decision, frame, memory.as_ref(), &params, &RunningMean).unwrap();
        // Призрака нет: среднее неподвижной сцены после пересчёта экспозиции — сам кадр
        // (включая отсчёты ниже нуля).
        for (output, current) in result.output.values().iter().zip(input.values()) {
            assert!(
                (output - current).abs() < 1e-6,
                "кадр {sequence}: {output} против {current}"
            );
        }
        let expected_count = sequence as f32 + 1.0;
        assert!(
            result
                .memory
                .counts()
                .counts()
                .iter()
                .all(|count| *count == expected_count)
        );
        memory = Some(result.memory);
    }
    assert_eq!(ledger.accounting().total_restarts(), 1);
    assert_eq!(ledger.accounting().restarts_of(RestartKind::FirstFrame), 1);
    assert_eq!(ledger.accounting().folds(), 2);
}
