//! Замер одной пары соседних кадров: картинка без подсказки, гироскоп (одна полоса и полосы
//! перекоса затвора), путь продукта и попиксельная проверка. Не знает ни о серии целиком, ни об отчёте.

use camera_motion::gyro::{self, GyroMotion, GyroPrediction};
use camera_motion::image_align::{self, ImageFit, TileState};
use camera_motion::{
    FrameStamp, FrameTiming, GyroConfig, ImageAlignConfig, ImagePair, MotionAnswer, MotionConfigError, MotionEstimator,
    TargetToReference,
};
use shell_contract::motion::GyroSample;

use crate::moving::{AlignedPair, measure_moving};
use crate::pair_record::{
    GyroMeasure, GyroSide, ImageMeasure, ImageSide, PairAdjacency, PairRecord, ProductPathImage, ProductSide,
};
use crate::probes::{Probe, ProbeLayout, ProbeShifts};
use crate::series_source::{AnalysedArea, PreparedFrame, SeriesFacts};
use crate::settings::MeasureSettings;
use crate::tile_rings::collect_samples;

/// Запас гироскопа вокруг пары кадров сверх перебора часов: выдержка и перекос затвора.
const GYRO_EXTRA_MARGIN_NANOS: f64 = 50_000_000.0;

/// Меряет пары одной серии: хранит всё, что от пары к паре не меняется.
pub struct PairMeasurer<'a> {
    settings: &'a MeasureSettings,
    source: &'a SeriesFacts,
    estimator: MotionEstimator,
    one_band: GyroConfig,
    banded: GyroConfig,
    image_config: ImageAlignConfig,
    layout: ProbeLayout,
    /// Запас среза гироскопа вокруг пары, нс.
    gyro_margin_nanos: f64,
}

impl<'a> PairMeasurer<'a> {
    /// Измеритель пар серии. Поправка часов гироскопа — из геометрии серии (профиль), как у продукта.
    /// Ошибка — настройки модуля движения непригодны (модуль отказался бы и в продукте).
    pub fn new(
        source: &'a SeriesFacts,
        settings: &'a MeasureSettings,
        image_config: ImageAlignConfig,
    ) -> Result<Self, MotionConfigError> {
        let mut one_band = settings.motion.gyro;
        one_band.rolling_shutter_bands = 1;
        let mut banded = one_band;
        banded.rolling_shutter_bands = settings.shutter_bands;
        let mut motion_config = settings.motion.clone();
        motion_config.gyro = one_band;
        motion_config.image = image_config;
        Ok(Self {
            settings,
            source,
            estimator: MotionEstimator::new(motion_config, source.geometry)?,
            one_band,
            banded,
            image_config,
            layout: ProbeLayout::new(source.frame_window(), settings.corner_inset_fraction),
            gyro_margin_nanos: settings.clock_scan.max_abs_ms() * 1e6 + GYRO_EXTRA_MARGIN_NANOS,
        })
    }

    pub fn layout(&self) -> &ProbeLayout {
        &self.layout
    }

    /// Показания гироскопа вокруг пары кадров (с запасом на перебор часов).
    pub fn gyro_around(&self, reference: &FrameTiming, target: &FrameTiming) -> &[GyroSample] {
        let from = reference.exposure_start().as_nanos() as f64 - self.gyro_margin_nanos;
        let end_of_target = target.exposure_start().as_nanos() as f64
            + target.readout_skew().as_nanos() as f64
            + target.exposure().as_nanos() as f64;
        self.source.gyro.between(from, end_of_target + self.gyro_margin_nanos)
    }

    /// Совмещение «цель → опорный» от подсказки `seed` (единичный перенос — «с нуля»).
    fn align_from(
        &self,
        reference: &PreparedFrame,
        target: &PreparedFrame,
        seed: &TargetToReference,
    ) -> Result<ImageFit, String> {
        image_align::align(&reference.pyramid, &target.pyramid, seed, &self.image_config)
            .map_err(|failure| format!("{failure:?}"))
    }

    /// Меряет пару.
    pub fn measure(&self, reference: &PreparedFrame, target: &PreparedFrame) -> PairRecord {
        let adjacency = match target.sequence.checked_sub(reference.sequence) {
            Some(1) => PairAdjacency::Adjacent,
            other => PairAdjacency::AcrossRecordingGap {
                missing_frames: other.map_or(0, |step| step.saturating_sub(1)),
            },
        };
        let timings = match (&reference.timing, &target.timing) {
            (Ok(reference_timing), Ok(target_timing)) => Ok((*reference_timing, *target_timing)),
            (Err(error), _) | (_, Err(error)) => Err(error.to_string()),
        };
        let whole_frame = self.source.area == AnalysedArea::WholeFrame;
        let gyro_prediction = match (&timings, whole_frame) {
            (Ok((reference_timing, target_timing)), true) => Some(self.predict_gyro(reference_timing, target_timing)),
            _ => None,
        };
        let gyro_transform = match &gyro_prediction {
            Some(Ok((one_band, _))) => Some(one_band.transform),
            _ => None,
        };

        // Правда — совмещение «с нуля»; совмещение от подсказки гироскопа — путь продукта, отдельно.
        let free_fit = self.align_from(reference, target, &TargetToReference::IDENTITY);
        let hinted_fit = gyro_transform.map(|seed| self.align_from(reference, target, &seed));
        let product_path = match &hinted_fit {
            Some(Ok(hinted)) => ProductPathImage::Measured {
                shifts: ProbeShifts::of(&hinted.transform, &self.layout),
            },
            Some(Err(reason)) => ProductPathImage::Failed { reason: reason.clone() },
            None => ProductPathImage::NoGyroHint,
        };
        let image = match &free_fit {
            Ok(fit) => ImageSide::Measured(self.image_measure(fit, product_path)),
            Err(reason) => ImageSide::NoTruth {
                reason: reason.clone(),
                product_path,
            },
        };
        let (gyro, product) = match (&timings, whole_frame, gyro_prediction) {
            (_, false, _) => (GyroSide::NotApplicable, ProductSide::NotApplicable),
            (Err(reason), true, _) => (
                GyroSide::Unavailable { reason: reason.clone() },
                ProductSide::Unavailable { reason: reason.clone() },
            ),
            (Ok((reference_timing, target_timing)), true, Some(prediction)) => {
                let gyro = match prediction {
                    Ok((one_band, banded)) => GyroSide::Measured(self.gyro_measure(&one_band, &banded)),
                    Err(reason) => GyroSide::Unavailable { reason },
                };
                let product = self.product_side(
                    PairFrames {
                        reference,
                        target,
                        reference_timing,
                        target_timing,
                    },
                    ImageAnswers {
                        hinted: hinted_fit.as_ref().and_then(|fit| fit.as_ref().ok()),
                        free: free_fit.as_ref().ok(),
                    },
                );
                (gyro, product)
            }
            (Ok(_), true, None) => (GyroSide::NotApplicable, ProductSide::NotApplicable),
        };
        // Попиксельная проверка — по правде: перенос «с нуля» не опирается на гироскоп.
        let moving = free_fit.as_ref().ok().and_then(|fit| {
            let (reference_level, target_level) = (reference.pyramid.level(0)?, target.pyramid.level(0)?);
            measure_moving(
                reference_level,
                target_level,
                AlignedPair {
                    transform: &fit.transform,
                    tiles: &fit.tiles,
                },
                (self.image_config.tile_columns, self.image_config.tile_rows),
                &self.settings.moving,
            )
            .ok()
        });
        let window = self.source.frame_window();
        let tile_samples = match (&free_fit, &gyro_transform) {
            (Ok(free), Some(gyro_transform)) => {
                collect_samples(free, gyro_transform, window.center(), window.half_diagonal())
            }
            _ => Vec::new(),
        };
        let tile_scatter_px = free_fit.as_ref().ok().and_then(tile_scatter);
        PairRecord {
            reference_frame: reference.index,
            target_frame: target.index,
            adjacency,
            image,
            gyro,
            product,
            moving,
            tile_samples,
            tile_scatter_px,
        }
    }

    /// Правда пары по совмещению «с нуля» `free` и путь продукта рядом.
    fn image_measure(&self, free: &ImageFit, product_path: ProductPathImage) -> ImageMeasure {
        let outlier_tiles = free
            .tiles
            .iter()
            .filter(|tile| matches!(tile.state, TileState::Outlier { .. }))
            .count();
        ImageMeasure {
            shifts: ProbeShifts::of(&free.transform, &self.layout),
            total_tiles: free.evidence.total_tiles,
            usable_tiles: free.evidence.usable_tiles,
            inlier_tiles: free.evidence.inlier_tiles,
            outlier_tiles: u32::try_from(outlier_tiles).unwrap_or(u32::MAX),
            residual_rms_px: free.evidence.residual.pixels(),
            product_path,
        }
    }

    /// Предсказание гироскопа: одна полоса (как у продукта) и полосы перекоса затвора.
    fn predict_gyro(&self, reference: &FrameTiming, target: &FrameTiming) -> Result<(GyroMotion, GyroMotion), String> {
        let samples = self.gyro_around(reference, target);
        let predict = |config: &GyroConfig| gyro::predict(&self.source.geometry, config, reference, target, samples);
        match (predict(&self.one_band), predict(&self.banded)) {
            (GyroPrediction::Ready(one), GyroPrediction::Ready(banded)) => Ok((one, banded)),
            (GyroPrediction::Unavailable(reason), _) | (_, GyroPrediction::Unavailable(reason)) => {
                Err(format!("{reason:?}"))
            }
        }
    }

    fn gyro_measure(&self, one_band: &GyroMotion, banded: &GyroMotion) -> GyroMeasure {
        GyroMeasure {
            one_band: ProbeShifts::of(&one_band.transform, &self.layout),
            banded: ProbeShifts::of(&banded.transform, &self.layout),
            rotation_device_rad: camera_to_device(self.source.geometry.gyro_axes(), one_band.rotation_at_center),
        }
    }

    fn product_side(&self, frames: PairFrames<'_>, answers: ImageAnswers<'_>) -> ProductSide {
        let stamp = |timing: &FrameTiming| FrameStamp {
            stream: self.source.stream.clone(),
            timing: *timing,
        };
        let samples = self.gyro_around(frames.reference_timing, frames.target_timing);
        let images = ImagePair {
            reference: &frames.reference.pyramid,
            target: &frames.target.pyramid,
        };
        match self.estimator.between(
            &stamp(frames.reference_timing),
            &stamp(frames.target_timing),
            samples,
            Some(images),
        ) {
            MotionAnswer::Ready(motion) => {
                let product_center = ProbeShifts::of(&motion.transform, &self.layout).at(Probe::Center);
                let difference_to = |fit: Option<&ImageFit>| {
                    fit.map(|fit| {
                        let image_center = ProbeShifts::of(&fit.transform, &self.layout).at(Probe::Center);
                        product_center.minus(image_center).norm()
                    })
                };
                ProductSide::Ready {
                    provenance: motion.provenance.into(),
                    center_difference_to_hinted_image_px: difference_to(answers.hinted),
                    center_difference_to_free_image_px: difference_to(answers.free),
                    expected_error_px: motion.expected_error.pixels(),
                }
            }
            MotionAnswer::Unavailable(reason) => ProductSide::Unavailable {
                reason: format!("{reason:?}"),
            },
        }
    }
}

/// Кадры пары с их временем (для пути продукта).
struct PairFrames<'a> {
    reference: &'a PreparedFrame,
    target: &'a PreparedFrame,
    reference_timing: &'a FrameTiming,
    target_timing: &'a FrameTiming,
}

/// Ответы картинки пары, с которыми сравнивается продукт: от подсказки гироскопа и «с нуля».
struct ImageAnswers<'a> {
    hinted: Option<&'a ImageFit>,
    free: Option<&'a ImageFit>,
}

/// Вектор в осях камеры → в оси устройства: матрица `GyroAxes` ортогональна (знаковая перестановка),
/// поэтому обратный перевод — транспонирование.
fn camera_to_device(axes: &camera_motion::GyroAxes, camera: [f64; 3]) -> [f64; 3] {
    let matrix = axes.matrix();
    std::array::from_fn(|device_axis| {
        (0..3)
            .map(|camera_axis| matrix[camera_axis][device_axis] * camera[camera_axis])
            .sum()
    })
}

/// Среднеквадратичный остаток всех измеренных плиток (согласных и несогласных) вокруг общего переноса.
fn tile_scatter(fit: &ImageFit) -> Option<f64> {
    let residuals: Vec<f64> = fit.tiles.iter().filter_map(|tile| tile.residual_px()).collect();
    (!residuals.is_empty())
        .then(|| (residuals.iter().map(|value| value * value).sum::<f64>() / residuals.len() as f64).sqrt())
}
