//! Угол кадра: шум в сырых отсчётах и шум после коррекции виньетирования.
//!
//! # Сырой угол против центра
//! Сенсор один, шум сырого отсчёта не должен зависеть от места: модель по корзинам угла должна совпасть с
//! моделью центра. Сравнение делается в агрегаторе (корзины областей разных ролей копятся раздельно).
//!
//! # После коррекции виньетирования
//! Продукт умножает отсчёт на усиление `g` точки: `y = g·x`, шум умножается на то же `g`, и дисперсия
//! становится `g·S·y + g²·O` ([`noise_model::NoiseModel::variance_after_gain`]). Здесь для каждого пикселя
//! угла берётся ТО ЖЕ усиление, которое применяет стадия (`LensShadingStep::gain_in_crop` из `isp-model`,
//! без второй копии математики), измеренная дисперсия пересчитывается `g²·var`, а сигнал — `g·x`. Корзины
//! по усиленному сигналу хранят сумму измеренной и сумму предсказанной дисперсии; их отношение — результат.

use std::sync::Arc;

use camera_contract::lens_shading::LensShadingCalibrationState;
use isp_model::cfa::BayerPattern;
use isp_model::lens_shading::{
    AppliedShadingGain, CorrectionStrength, CropInValidArea, LensShadingControl, LensShadingGainMap,
    LensShadingSampling, LensShadingSkipReason, LensShadingStep,
};
use noise_model::{AppliedGain, NoiseModel, NormalizedSignal};
use serde::Serialize;

use crate::binning::{BinSet, BinnedPixel, BinningMode, PixelView, bin_region_with};
use crate::geometry::PlaneGeometry;
use crate::levels::ChannelLevels;
use crate::loader::RegionFrames;
use crate::series_facts::SeriesFacts;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Почему коррекцию угла проверить нельзя.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum CornerSkipReason {
    /// У потока нет калибровки виньетирования.
    NotCalibrated,
    /// Стадия коррекции выключена управлением.
    DisabledByControl,
    /// Мозаика не Bayer 2×2 или не поддерживается эталоном ISP.
    UnsupportedMosaic { message: String },
    /// Вырезка не годится для привязки к карте усилений.
    InvalidCrop { message: String },
    /// Карту усилений для потока построить не удалось.
    GainMapUnavailable { message: String },
    /// Слишком много пикселей угла выпало из проверки (доля выше `corner_max_dropped_share`).
    TooManyPixelsDropped {
        /// Сколько выпало.
        dropped: usize,
        /// Из скольких.
        considered: usize,
    },
    /// Эталонной модели для серии нет (ни профиля телефона, ни записи в таблице): предсказывать нечем.
    NoReferenceModel,
}

/// Корзины усиленного угла серии или причина, почему их нет.
#[derive(Debug, Clone)]
pub enum CornerCorrectedBins {
    /// Корзины по усиленному сигналу: сумма измеренной и предсказанной дисперсии.
    Computed(BinSet, DroppedCornerPixels),
    /// Проверка невозможна.
    Skipped(CornerSkipReason),
}

/// Стадия усиления потока: строится один раз на серию.
pub struct StreamShading {
    step: LensShadingStep,
}

impl StreamShading {
    /// Стадия по калибровке потока (полная сила коррекции).
    pub fn for_stream(facts: &SeriesFacts) -> Result<Self, CornerSkipReason> {
        let stream = &facts.stream;
        let LensShadingCalibrationState::Calibrated(calibration) = &stream.lens_shading else {
            return Err(CornerSkipReason::NotCalibrated);
        };
        let map = LensShadingGainMap::for_stream(
            calibration,
            &stream.sensor_area,
            stream.valid_area.size,
            CorrectionStrength::FULL,
        )
        .map_err(|error| CornerSkipReason::GainMapUnavailable {
            message: error.to_string(),
        })?;
        let step = LensShadingStep::decide(
            Some(&Arc::new(map)),
            LensShadingControl::Enabled(CorrectionStrength::FULL),
        );
        Ok(Self { step })
    }
}

/// Положение области внутри полезной области потока. Область вне полезной или выходящая за неё — различимая
/// причина пропуска, а не молчаливое зажатие координат к нулю.
pub(crate) fn crop_in_valid_area(
    geometry: PlaneGeometry,
    valid: camera_contract::geometry::PixelRect,
) -> Result<CropInValidArea, CornerSkipReason> {
    let outside = |message: String| CornerSkipReason::InvalidCrop { message };
    let (Some(left), Some(top)) = (
        geometry.left.checked_sub(valid.left),
        geometry.top.checked_sub(valid.top),
    ) else {
        return Err(outside(format!(
            "область ({}, {}) левее или выше полезной области ({}, {})",
            geometry.left, geometry.top, valid.left, valid.top
        )));
    };
    let fits = u64::from(left) + u64::from(geometry.width) <= u64::from(valid.size.width)
        && u64::from(top) + u64::from(geometry.height) <= u64::from(valid.size.height);
    if !fits {
        return Err(outside(format!(
            "область {}×{} с началом ({left}, {top}) не помещается в полезную область {:?}",
            geometry.width, geometry.height, valid.size
        )));
    }
    CropInValidArea::at(left, top, valid.size).map_err(|error| outside(error.to_string()))
}

/// Корзины усиленного угла по статистике области.
pub fn bin_corrected_corner(
    region: &RegionFrames,
    stats: &TemporalStats,
    facts: &SeriesFacts,
    levels: &ChannelLevels,
    phone_model: Option<&NoiseModel>,
    excluded_pixels: Option<&[bool]>,
    settings: &AnalysisSettings,
) -> CornerCorrectedBins {
    let Some(model) = phone_model else {
        return CornerCorrectedBins::Skipped(CornerSkipReason::NoReferenceModel);
    };
    let pattern = match BayerPattern::from_layout(facts.stream.mosaic.layout) {
        Ok(pattern) => pattern,
        Err(error) => {
            return CornerCorrectedBins::Skipped(CornerSkipReason::UnsupportedMosaic {
                message: error.to_string(),
            });
        }
    };
    let crop = match crop_in_valid_area(region.geometry, facts.stream.valid_area) {
        Ok(crop) => crop,
        Err(reason) => return CornerCorrectedBins::Skipped(reason),
    };
    let shading = match StreamShading::for_stream(facts) {
        Ok(shading) => shading,
        Err(reason) => return CornerCorrectedBins::Skipped(reason),
    };
    if let LensShadingStep::Skip(reason) = &shading.step {
        return CornerCorrectedBins::Skipped(match reason {
            LensShadingSkipReason::NotCalibrated => CornerSkipReason::NotCalibrated,
            LensShadingSkipReason::DisabledByControl => CornerSkipReason::DisabledByControl,
        });
    }
    let width = region.geometry.width as usize;
    let mut dropped = DroppedCornerPixels::default();
    let set = bin_region_with(
        stats,
        levels,
        settings,
        // Одна точка на серию и позицию (суммы измеренной и предсказанной дисперсии по всем пикселям угла):
        // раскладка по выборочному среднему смещает края корзин (см. `BinningMode::SeriesPoint`).
        BinningMode::SeriesPoint,
        excluded_pixels,
        |pixel| {
            let (x, y) = ((pixel.index % width) as u32, (pixel.index / width) as u32);
            // Усиление ровно той же формулой, что применяет стадия ISP (общий код `isp-model`).
            let applied = shading
                .step
                .gain_in_crop(crop, pattern, (x, y), LensShadingSampling::PerSample);
            dropped.considered += 1;
            match corner_pixel_contribution(applied, &pixel, model) {
                Ok(contribution) => Some(contribution),
                Err(reason) => {
                    dropped.count(reason);
                    None
                }
            }
        },
    );
    if dropped.share() > settings.corner_max_dropped_share {
        return CornerCorrectedBins::Skipped(CornerSkipReason::TooManyPixelsDropped {
            dropped: dropped.total(),
            considered: dropped.considered,
        });
    }
    CornerCorrectedBins::Computed(set, dropped)
}

/// Почему пиксель угла не вошёл в проверку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PixelDrop {
    /// Стадия коррекции для пикселя не дала усиления.
    StageSkipped,
    /// Усиление не конечное или не положительное.
    InvalidGain,
    /// Усиленный сигнал не конечен.
    InvalidSignal,
}

/// Вклад пикселя угла: измеренная дисперсия `g²·var` против `variance_after_gain`; отказ — с причиной.
pub(crate) fn corner_pixel_contribution(
    applied_gain: AppliedShadingGain,
    pixel: &PixelView,
    model: &NoiseModel,
) -> Result<BinnedPixel, PixelDrop> {
    let AppliedShadingGain::Gain(gain) = applied_gain else {
        return Err(PixelDrop::StageSkipped);
    };
    let gain = f64::from(gain);
    let applied = AppliedGain::new(gain).map_err(|_| PixelDrop::InvalidGain)?;
    let gained_signal = gain * pixel.signal;
    let normalized = NormalizedSignal::new(gained_signal).map_err(|_| PixelDrop::InvalidSignal)?;
    let predicted = model.variance_after_gain(pixel.position, normalized, applied).value();
    Ok(BinnedPixel {
        signal: gained_signal,
        variance: gain * gain * pixel.variance,
        profile_variance: Some(predicted),
    })
}

/// Сколько пикселей угла выпало из проверки и почему.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct DroppedCornerPixels {
    /// Пикселей, дошедших до расчёта усиления.
    pub considered: usize,
    /// Стадия не дала усиления.
    pub stage_skipped: usize,
    /// Усиление нечисловое или неположительное.
    pub invalid_gain: usize,
    /// Усиленный сигнал нечисловой.
    pub invalid_signal: usize,
}

impl DroppedCornerPixels {
    fn count(&mut self, reason: PixelDrop) {
        match reason {
            PixelDrop::StageSkipped => self.stage_skipped += 1,
            PixelDrop::InvalidGain => self.invalid_gain += 1,
            PixelDrop::InvalidSignal => self.invalid_signal += 1,
        }
    }

    /// Всего выпало.
    pub fn total(&self) -> usize {
        self.stage_skipped + self.invalid_gain + self.invalid_signal
    }

    /// Доля выпавших среди дошедших до расчёта.
    pub fn share(&self) -> f64 {
        if self.considered == 0 {
            0.0
        } else {
            self.total() as f64 / self.considered as f64
        }
    }

    /// Складывает счётчики другой серии.
    pub fn add(&mut self, other: &Self) {
        self.considered += other.considered;
        self.stage_skipped += other.stage_skipped;
        self.invalid_gain += other.invalid_gain;
        self.invalid_signal += other.invalid_signal;
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::{PixelRect, PixelSize};
    use noise_model::{ChannelNoise, QuadPosition};

    use super::*;

    fn model() -> NoiseModel {
        NoiseModel::from_channels([ChannelNoise { shot: 1e-3, read: 1e-6 }; 4]).unwrap()
    }

    fn pixel() -> PixelView {
        PixelView {
            index: 0,
            position: QuadPosition::all()[0],
            signal: 0.1,
            variance: 2e-5,
        }
    }

    #[test]
    fn dropped_pixels_are_classified_by_reason_and_valid_gain_contributes() {
        let ok = corner_pixel_contribution(AppliedShadingGain::Gain(2.0), &pixel(), &model()).unwrap();
        assert!((ok.signal - 0.2).abs() < 1e-12 && (ok.variance - 8e-5).abs() < 1e-15);
        assert_eq!(
            corner_pixel_contribution(
                AppliedShadingGain::Skipped(LensShadingSkipReason::NotCalibrated),
                &pixel(),
                &model()
            )
            .unwrap_err(),
            PixelDrop::StageSkipped
        );
        assert_eq!(
            corner_pixel_contribution(AppliedShadingGain::Gain(f32::NAN), &pixel(), &model()).unwrap_err(),
            PixelDrop::InvalidGain
        );
        assert_eq!(
            corner_pixel_contribution(AppliedShadingGain::Gain(0.0), &pixel(), &model()).unwrap_err(),
            PixelDrop::InvalidGain
        );
        let mut counters = DroppedCornerPixels {
            considered: 4,
            ..Default::default()
        };
        counters.count(PixelDrop::InvalidGain);
        counters.count(PixelDrop::StageSkipped);
        assert_eq!((counters.total(), counters.share()), (2, 0.5));
    }

    fn valid() -> PixelRect {
        PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(128, 128),
        }
    }

    fn area(left: u32, top: u32, side: u32) -> PlaneGeometry {
        PlaneGeometry {
            left,
            top,
            width: side,
            height: side,
        }
    }

    #[test]
    fn area_inside_the_valid_area_is_accepted() {
        assert!(crop_in_valid_area(area(0, 0, 64), valid()).is_ok());
        assert!(crop_in_valid_area(area(64, 64, 64), valid()).is_ok());
    }

    #[test]
    fn area_outside_or_overflowing_the_valid_area_is_an_invalid_crop_not_a_clamp() {
        // Полезная область начинается в (8, 8): область в (0, 0) лежит вне неё — раньше координаты зажимались к 0.
        let shifted = PixelRect {
            left: 8,
            top: 8,
            size: PixelSize::new(128, 128),
        };
        assert!(matches!(
            crop_in_valid_area(area(0, 0, 64), shifted),
            Err(CornerSkipReason::InvalidCrop { .. })
        ));
        // Выходит за правый нижний край.
        assert!(matches!(
            crop_in_valid_area(area(80, 0, 64), valid()),
            Err(CornerSkipReason::InvalidCrop { .. })
        ));
    }
}
