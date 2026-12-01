//! Сводит гироскоп и картинку в один ответ по правилу камеры.
//!
//! Порядок решения:
//! 1. Кадры из разных потоков или в обратном порядке — ответа нет сразу (память чужая или ошибка
//!    вызывающего), гироскоп и картинка не смотрятся.
//! 2. Гироскоп даёт подсказку (или исход «нет показаний / дыра»). Без подсказки поиск по картинке
//!    начинается с «движения нет» и находит только то, что умещается в пирамиду.
//! 3. Картинка, если её дали и она сошлась, уточняет подсказку — это ответ.
//! 4. Без картинки отвечает гироскоп, но с ожидаемой ошибкой по замеру для этой камеры: при
//!    работающей стабилизации без данных линзы она в разы больше (геометрия камеры говорит, какая
//!    стабилизация). Шумодав по ошибке решает сам, ослабить память или сбросить.
//! 5. Ни гироскопа, ни годной картинки — исход «нет данных» с обеими причинами.
//!
//! Ожидаемая ошибка ответа — всегда ошибка переноса у оптической оси (см. `FrameMotion::expected_error`).
//!
//! «Слишком велико» проверяется по сдвигу оптической оси: и у подсказки (быстрая панорама, где
//! стабилизация уже не гасит), и у итога.

use shell_contract::motion::GyroSample;

use crate::answer::{FrameMotion, ImageCheck, ImageVerdict, MotionAnswer, MotionProvenance, NoMotionReason};
use crate::config::MotionConfig;
use crate::config_validation::MotionConfigError;
use crate::geometry::{CameraGeometry, OpticalStabilization};
use crate::gyro::{self, GyroPrediction};
use crate::image_align::{self, ImageFit, LumaPyramid};
use crate::timing::FrameStamp;
use crate::transform::TargetToReference;
use crate::units::PixelDistance;

/// Яркость двух кадров для уточнения по картинке.
#[derive(Debug, Clone, Copy)]
pub struct ImagePair<'a> {
    pub reference: &'a LumaPyramid,
    pub target: &'a LumaPyramid,
}

/// Оценщик движения одной камеры: её геометрия и настройки. Состояния между запросами нет.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionEstimator {
    config: MotionConfig,
    geometry: CameraGeometry,
}

impl MotionEstimator {
    /// Оценщик для камеры `geometry` (в ней и поправка часов этой камеры) с настройками `config`.
    /// Настройки проверяются здесь: непригодные — ошибка, а не тихо странные ответы потом.
    pub fn new(config: MotionConfig, geometry: CameraGeometry) -> Result<Self, MotionConfigError> {
        config.validate()?;
        Ok(Self { config, geometry })
    }

    pub fn config(&self) -> &MotionConfig {
        &self.config
    }

    pub fn geometry(&self) -> &CameraGeometry {
        &self.geometry
    }

    /// Как кадр-цель лёг на опорный кадр. `gyro` — показания, покрывающие интервал кадров с
    /// запасом (копия из кольца; модуль её только читает). `images` — яркость обоих кадров,
    /// если нужно уточнение по картинке.
    pub fn between(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        gyro: &[GyroSample],
        images: Option<ImagePair<'_>>,
    ) -> MotionAnswer {
        if let Some(reason) = incompatible_frames(reference, target) {
            return MotionAnswer::Unavailable(reason);
        }
        let prediction = gyro::predict(
            &self.geometry,
            &self.config.gyro,
            &reference.timing,
            &target.timing,
            gyro,
        );
        let seed = match &prediction {
            GyroPrediction::Ready(motion) => {
                if let Some(too_large) = self.too_large(&motion.transform) {
                    return too_large;
                }
                motion.transform
            }
            GyroPrediction::Unavailable(_) => TargetToReference::IDENTITY,
        };
        let image = images.map(|pair| image_align::align(pair.reference, pair.target, &seed, &self.config.image));
        match (prediction, image) {
            (prediction, Some(Ok(fit))) => self.image_answer(&prediction, &fit),
            (GyroPrediction::Ready(motion), image) => MotionAnswer::Ready(FrameMotion {
                transform: motion.transform,
                provenance: MotionProvenance::Gyro,
                expected_error: self.gyro_only_error(&motion.transform),
                image: match image {
                    Some(Err(failure)) => ImageCheck::Rejected(failure),
                    _ => ImageCheck::NotProvided,
                },
                gyro_disagreement: None,
            }),
            (GyroPrediction::Unavailable(gyro), image) => MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
                gyro,
                image: match image {
                    Some(Err(failure)) => ImageVerdict::Unreliable(failure),
                    _ => ImageVerdict::NotProvided,
                },
            }),
        }
    }

    /// Как кадр-цель лёг на опорный кадр по картинке от заданного начального приближения `seed`
    /// (например, при прямом совмещении текущего кадра с кадровым якорем по предыдущему кадру
    /// `prev_to_anchor` без накопления ошибки гироскопа на OIS-камерах).
    ///
    /// В отличие от [`Self::between`], `seed` служит только подсказкой поиска: если картинка
    /// не сошлась, метод не подставляет неподтверждённый `seed`, а честно возвращает
    /// [`MotionAnswer::Unavailable`].
    pub fn align_to_reference_with_seed(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        seed: &TargetToReference,
        images: ImagePair<'_>,
    ) -> MotionAnswer {
        if let Some(reason) = incompatible_frames(reference, target) {
            return MotionAnswer::Unavailable(reason);
        }
        if let Some(too_large) = self.too_large(seed) {
            return too_large;
        }
        match image_align::align(images.reference, images.target, seed, &self.config.image) {
            Ok(fit) => self.image_answer(
                &GyroPrediction::Unavailable(crate::answer::GyroUnavailable::NoSamples),
                &fit,
            ),
            Err(failure) => MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
                gyro: crate::answer::GyroUnavailable::NoSamples,
                image: ImageVerdict::Unreliable(failure),
            }),
        }
    }

    /// Ответ по сошедшейся картинке: она уточнила подсказку гироскопа или ответила одна.
    fn image_answer(&self, prediction: &GyroPrediction, fit: &ImageFit) -> MotionAnswer {
        if let Some(too_large) = self.too_large(&fit.transform) {
            return too_large;
        }
        let axis = self.geometry.principal_point();
        let (provenance, gyro_disagreement) = match prediction {
            GyroPrediction::Ready(motion) => (
                MotionProvenance::GyroRefinedByImage,
                Some(motion.transform.map(axis).distance_to(fit.transform.map(axis))),
            ),
            GyroPrediction::Unavailable(_) => (MotionProvenance::ImageOnly, None),
        };
        MotionAnswer::Ready(FrameMotion {
            transform: fit.transform,
            provenance,
            expected_error: fit.expected_error_at(axis),
            image: ImageCheck::Confirmed(fit.evidence),
            gyro_disagreement,
        })
    }

    /// Ожидаемая ошибка у оптической оси ответа только по гироскопу для этой камеры (замер 04).
    fn gyro_only_error(&self, predicted: &TargetToReference) -> PixelDistance {
        let limits = &self.config.limits;
        let rule = match self.geometry.stabilization() {
            OpticalStabilization::Absent => limits.gyro_only_without_stabilization,
            OpticalStabilization::ActiveUnreported => limits.gyro_only_with_stabilization,
        };
        let axis = self.geometry.principal_point();
        rule.for_predicted_shift(axis.distance_to(predicted.map(axis)))
    }

    /// Исход «слишком велико», если перенос уводит оптическую ось дальше предела.
    fn too_large(&self, transform: &TargetToReference) -> Option<MotionAnswer> {
        let axis = self.geometry.principal_point();
        let center_shift = axis.distance_to(transform.map(axis));
        // `!(≤)`, а не `>`: перенос с NaN тоже «слишком велик», а не молча годен.
        let within_limit = center_shift.pixels() <= self.config.limits.max_center_shift_px;
        (!within_limit).then_some(MotionAnswer::Unavailable(NoMotionReason::TooLarge { center_shift }))
    }
}

/// Кадры, которые совмещать нельзя вовсе: разные потоки или цель не позже опорного.
fn incompatible_frames(reference: &FrameStamp, target: &FrameStamp) -> Option<NoMotionReason> {
    if reference.stream != target.stream {
        return Some(NoMotionReason::DifferentStream);
    }
    (target.timing.exposure_start() <= reference.timing.exposure_start())
        .then_some(NoMotionReason::TargetNotAfterReference)
}

#[cfg(test)]
#[path = "estimator_tests.rs"]
mod estimator_tests;
