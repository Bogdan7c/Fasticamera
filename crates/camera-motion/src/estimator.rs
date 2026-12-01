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

use crate::answer::{
    FrameMotion, ImageCheck, ImageFailure, ImageVerdict, MotionAnswer, MotionProvenance, NoMotionReason,
};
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

/// Предсказание гироскопа и начальное приближение, подготовленные до запуска совмещения по картинке.
/// Используется как единая граница для CPU-эталона и GPU-совмещения (`motion-vulkan`).
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedGyroSeed {
    prediction: GyroPrediction,
    seed: TargetToReference,
}

impl PreparedGyroSeed {
    /// Начальное приближение для уточнения по картинке (`IDENTITY`, если гироскоп недоступен).
    pub fn seed(&self) -> TargetToReference {
        self.seed
    }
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
        let prepared = match self.prepare_gyro_seed(reference, target, gyro) {
            Ok(prepared) => prepared,
            Err(early_answer) => return early_answer,
        };
        let image =
            images.map(|pair| image_align::align(pair.reference, pair.target, &prepared.seed, &self.config.image));
        self.resolve_with_prepared_seed(reference, target, gyro, prepared, image)
    }

    /// Первый шаг сведения: проверяет совместимость кадров, считает предсказание гироскопа
    /// и отсекает «слишком велико» / «сильный смаз за выдержку» до тяжёлого поиска по картинке.
    #[expect(
        clippy::result_large_err,
        reason = "MotionAnswer возвращается только при редком раннем отказе; на стеке без лишних аллокаций"
    )]
    pub fn prepare_gyro_seed(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        gyro: &[GyroSample],
    ) -> Result<PreparedGyroSeed, MotionAnswer> {
        if let Some(reason) = incompatible_frames(reference, target) {
            return Err(MotionAnswer::Unavailable(reason));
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
                    return Err(too_large);
                }
                if let Some(blurred) = self.excessive_blur(reference, target, gyro, &motion.transform) {
                    return Err(blurred);
                }
                motion.transform
            }
            GyroPrediction::Unavailable(_) => TargetToReference::IDENTITY,
        };
        Ok(PreparedGyroSeed { prediction, seed })
    }

    /// Второй шаг сведения: принимает готовый [`ImageFit`] (например, от GPU-совмещения) и
    /// применяет единые правила источника, ожидаемой ошибки, смаза и отказов.
    pub fn resolve_with_prepared_seed(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        gyro: &[GyroSample],
        prepared: PreparedGyroSeed,
        image: Option<Result<ImageFit, ImageFailure>>,
    ) -> MotionAnswer {
        match (prepared.prediction, image) {
            (prediction, Some(Ok(fit))) => self.image_answer(reference, target, gyro, &prediction, &fit),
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
            (GyroPrediction::Unavailable(gyro_err), image) => MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
                gyro: gyro_err,
                image: match image {
                    Some(Err(failure)) => ImageVerdict::Unreliable(failure),
                    _ => ImageVerdict::NotProvided,
                },
            }),
        }
    }

    /// Упрощённый вызов [`Self::prepare_gyro_seed`] + [`Self::resolve_with_prepared_seed`] для готового
    /// результата совмещения по картинке.
    pub fn resolve_with_image_fit(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        gyro: &[GyroSample],
        image: Option<Result<ImageFit, ImageFailure>>,
    ) -> MotionAnswer {
        match self.prepare_gyro_seed(reference, target, gyro) {
            Ok(prepared) => self.resolve_with_prepared_seed(reference, target, gyro, prepared, image),
            Err(early_answer) => early_answer,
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
        if let Some(blurred) = self.excessive_blur_from_shift(reference, target, seed) {
            return blurred;
        }
        let image = image_align::align(images.reference, images.target, seed, &self.config.image);
        self.resolve_anchor_with_image_fit(reference, target, image)
    }

    /// Завершает прямое совмещение с якорем по готовому [`ImageFit`] (например, с GPU) без
    /// подстановки неподтверждённого `seed` при отказе картинки.
    pub fn resolve_anchor_with_image_fit(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        image: Result<ImageFit, ImageFailure>,
    ) -> MotionAnswer {
        if let Some(reason) = incompatible_frames(reference, target) {
            return MotionAnswer::Unavailable(reason);
        }
        match image {
            Ok(fit) => self.image_answer(
                reference,
                target,
                &[],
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
    fn image_answer(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        gyro: &[GyroSample],
        prediction: &GyroPrediction,
        fit: &ImageFit,
    ) -> MotionAnswer {
        if let Some(too_large) = self.too_large(&fit.transform) {
            return too_large;
        }
        if let Some(blurred) = self.excessive_blur(reference, target, gyro, &fit.transform) {
            return blurred;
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

    /// Исход «сильный смаз за выдержку» (бэклог 14): сначала интеграл гироскопа за время выдержки
    /// целевого кадра; без гироскопа — оценка по скорости `сдвиг · выдержка / Δt_кадров`.
    fn excessive_blur(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        gyro: &[GyroSample],
        transform: &TargetToReference,
    ) -> Option<MotionAnswer> {
        if let Some(blur_px) = gyro::predict_exposure_blur(&self.geometry, &self.config.gyro, &target.timing, gyro) {
            let within_limit = blur_px.pixels() <= self.config.limits.max_exposure_blur_px;
            return (!within_limit).then_some(MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur {
                blur_px,
            }));
        }
        self.excessive_blur_from_shift(reference, target, transform)
    }

    /// Оценка смаза за выдержку по среднему сдвигу между кадрами: `сдвиг · выдержка / Δt_кадров`.
    /// Для длинной выдержки при панораме срабатывает, а при короткой дневной выдержке или большом
    /// интервале до кадрового якоря (многокадровый разрыв) — нет.
    fn excessive_blur_from_shift(
        &self,
        reference: &FrameStamp,
        target: &FrameStamp,
        transform: &TargetToReference,
    ) -> Option<MotionAnswer> {
        let clock = self.geometry.clock_offset();
        let dt_ns = target.timing.center_mid_exposure_nanos(clock) - reference.timing.center_mid_exposure_nanos(clock);
        let exposure_ns = target.timing.exposure().as_nanos() as f64;
        if !(dt_ns.is_finite() && dt_ns > 0.0 && exposure_ns.is_finite()) {
            return None;
        }
        let axis = self.geometry.principal_point();
        let center_shift = axis.distance_to(transform.map(axis)).pixels();
        let blur_px = PixelDistance(center_shift * (exposure_ns / dt_ns));
        let within_limit = blur_px.pixels() <= self.config.limits.max_exposure_blur_px;
        (!within_limit).then_some(MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur {
            blur_px,
        }))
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
