//! Правило кандидата проверяется отдельно от рамки: контекст отсчёта собирается руками через
//! публичный API — так кандидаты сессии 05 пишут тесты своего правила.

// Вспомогательные функции вне `#[test]` clippy.toml не покрывает; падение здесь — провал теста.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::convert::Infallible;

use camera_contract::geometry::PixelSize;
use denoise_model::{
    AccumulationLimit, BayerLayout, ExposureRatio, FoldAlignment, FoldedSample, NoiseThresholds, PlaneGeometry,
    PlaneOrigin, SameColourNeighbourhood, SampleClip, SampleContext, SampleNoise, SensorSaturation, TemporalRule,
    WarpedHistory,
};
use noise_model::{AppliedGain, ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

/// Пример правила: насыщенную историю не берёт, иначе — среднее с весом истории.
struct SkipSaturatedHistory;

impl TemporalRule for SkipSaturatedHistory {
    type Error = Infallible;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, Infallible> {
        Ok(match sample.history {
            Some(history) if history.saturation == SensorSaturation::Unsaturated => FoldedSample {
                value: (sample.current + history.value * history.count) / (history.count + 1.0),
                count: (history.count + 1.0).min(sample.limit.frames()),
            },
            _ => FoldedSample {
                value: sample.current,
                count: 1.0,
            },
        })
    }
}

fn noise() -> SampleNoise {
    let model = NoiseModel::from_channels([ChannelNoise { shot: 4e-3, read: 1e-5 }; 4]).unwrap();
    match NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    }) {
        NoiseThresholds::Ready(noise) => noise,
        NoiseThresholds::Unavailable(reason) => panic!("{reason:?}"),
    }
}

fn context(noise: &SampleNoise, history: Option<WarpedHistory>) -> SampleContext<'_> {
    let geometry =
        PlaneGeometry::new(PixelSize::new(4, 4), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb).unwrap();
    SampleContext {
        x: 1,
        y: 1,
        colour: geometry.colour_at(1, 1),
        quad: geometry.quad_position(1, 1),
        current: 0.2,
        gain: AppliedGain::UNITY,
        current_clip: SampleClip::BelowClip,
        current_saturation: SensorSaturation::Unsaturated,
        neighbours: SameColourNeighbourhood::from_lookup(|_, _| Some(0.2)),
        history,
        exposure_ratio: ExposureRatio::UNITY,
        alignment: FoldAlignment::AssumedStatic,
        limit: AccumulationLimit::new(8.0).unwrap(),
        noise,
    }
}

#[test]
fn hand_built_context_drives_a_candidate_rule() {
    let noise = noise();
    let honest = WarpedHistory {
        value: 0.4,
        count: 3.0,
        clip: SampleClip::BelowClip,
        saturation: SensorSaturation::Unsaturated,
    };
    let folded = SkipSaturatedHistory.fold(&context(&noise, Some(honest))).unwrap();
    assert!((folded.value - (0.2 + 0.4 * 3.0) / 4.0).abs() < 1e-6);
    assert_eq!(folded.count, 4.0);

    let saturated = WarpedHistory {
        saturation: SensorSaturation::Saturated,
        ..honest
    };
    let dropped = SkipSaturatedHistory.fold(&context(&noise, Some(saturated))).unwrap();
    assert_eq!((dropped.value, dropped.count), (0.2, 1.0));

    // Дисперсия истории по помощнику — дисперсия модели при значении истории / число кадров.
    let with_history = context(&noise, Some(honest));
    let single = with_history.noise_variance_at(0.4).unwrap().value();
    let history = with_history.history_noise_variance().unwrap().unwrap().value();
    assert!((history - single / 3.0).abs() < 1e-15);
    assert_eq!(context(&noise, None).history_noise_variance().unwrap(), None);
}
