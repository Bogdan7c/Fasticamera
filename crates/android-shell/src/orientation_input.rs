//! Вход ориентации: прореживатель по времени + классификатор в одном типе.
//!
//! Зачем отдельный тип: связка «сколько отсчётов дойдёт до классификатора» и «что он по ним решит» —
//! инвариант «акселерометр сцены на 400 Гц не меняет ориентацию». Живёт в нейтральном коде, чтобы его
//! держал тест на ПК, а замыкание потока датчика на телефоне только передаёт сюда отсчёты.

use shell_contract::motion::SensorRate;
use shell_contract::orientation::DeviceOrientation;

use crate::orientation_classifier::{
    AccelerationSample, OrientationClassifier, OrientationClassifierConfig, OrientationConfigError,
};
use crate::sample_thinner::{MinIntervalPercent, SampleThinner, ThinningDecision};

/// Отсчёты акселерометра → смена ориентации; лишние (быстрее `rate`) отсчёты отбрасываются до классификатора.
#[derive(Debug, Clone)]
pub struct OrientationInput {
    thinner: SampleThinner,
    classifier: OrientationClassifier,
}

impl OrientationInput {
    /// `rate` — частота, которую ждёт ориентация (50 Гц).
    pub fn new(
        classifier_config: OrientationClassifierConfig,
        rate: SensorRate,
        min_interval: MinIntervalPercent,
    ) -> Result<Self, OrientationConfigError> {
        Ok(Self {
            thinner: SampleThinner::for_rate(rate, min_interval),
            classifier: OrientationClassifier::new(classifier_config)?,
        })
    }

    /// Принимает отсчёт; возвращает новую ориентацию, только если она сменилась.
    pub fn observe(&mut self, sample: AccelerationSample) -> Option<DeviceOrientation> {
        match self.thinner.admit(sample.time) {
            ThinningDecision::Skip => None,
            ThinningDecision::Pass => self.classifier.observe(sample),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use shell_contract::clock::BoottimeNanos;

    use super::*;

    const GRAVITY: f32 = 9.806_65;

    fn input() -> OrientationInput {
        OrientationInput::new(
            OrientationClassifierConfig::default(),
            SensorRate::new(NonZeroU32::new(50).expect("частота")),
            MinIntervalPercent::new(75).expect("процент"),
        )
        .expect("пороги допустимы")
    }

    /// Телефон секунду стоит в портрете, потом секунду в левой альбомной; отсчёты идут с шагом `step_us`.
    /// Возвращает смены ориентации: (метка датчика, новая ориентация).
    fn orientation_changes(step_us: i64) -> Vec<(i64, DeviceOrientation)> {
        let mut input = input();
        let mut changes = Vec::new();
        let mut time_us = 0;
        while time_us < 2_000_000 {
            let (x, y) = if time_us < 1_000_000 {
                (0.0, GRAVITY)
            } else {
                (GRAVITY, 0.0)
            };
            let sample = AccelerationSample {
                x,
                y,
                z: 0.0,
                time: BoottimeNanos::from_nanos(time_us * 1_000),
            };
            if let Some(orientation) = input.observe(sample) {
                changes.push((time_us, orientation));
            }
            time_us += step_us;
        }
        changes
    }

    #[test]
    fn a_400_hz_accelerometer_gives_the_same_orientation_changes_as_a_50_hz_one() {
        let at_50_hz = orientation_changes(20_000);
        let at_400_hz = orientation_changes(2_500);
        // Две смены: «ничего → портрет» после выдержки и «портрет → альбомная» через секунду.
        assert_eq!(at_50_hz.len(), 2, "{at_50_hz:?}");
        let orientations =
            |changes: &[(i64, DeviceOrientation)]| changes.iter().map(|change| change.1).collect::<Vec<_>>();
        assert_eq!(orientations(&at_400_hz), orientations(&at_50_hz));
        assert_eq!(
            orientations(&at_50_hz),
            vec![DeviceOrientation::Portrait, DeviceOrientation::LandscapeLeft]
        );
        // Время смены — по времени датчика, расхождение не больше одного периода 50 Гц.
        for (fast, slow) in at_400_hz.iter().zip(&at_50_hz) {
            assert!((fast.0 - slow.0).abs() <= 20_000, "{fast:?} против {slow:?}");
        }
    }
}
