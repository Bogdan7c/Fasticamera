//! Подготовка вида «Совмещение» к серии: профиль движения устройства, геометрия камеры серии, время кадров.
//!
//! Всё, что может не получиться по причине серии (профиль не читается, камеры нет в профиле, вырезка, неполный
//! паспорт кадра), заканчивается названной причиной [`AlignmentUnavailable`], а не паникой: вид покажет её словами.
//!
//! Профиль читается один раз на запуск окна (файл `device-profiles/<устройство>/camera-motion.json`), а геометрия
//! строится на каждую серию: она зависит от размера и положения полезной области потока.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use camera_contract::frame_passport::RawFramePassport;
use camera_contract::geometry::PixelRect;
use camera_motion::image_align::{MosaicOrigin, MosaicView};
use camera_motion::{
    ClockOffset, DeviceMotionProfile, FrameStamp, FrameTiming, ImageAlignConfig, MotionConfig, MotionEstimator,
    PassportTimingFields, StreamEpoch, StreamGeometryFacts, StreamKey,
};
use raw_series::manifest::SeriesManifest;

use super::planes::LumaWhite;
use crate::engine::alignment_api::AlignmentUnavailable;
use crate::frame_params::ShadingPolicy;

/// Профиль движения, как его узнал стенд: разобранный или с причиной, почему его нет.
pub type LoadedMotionProfile = Result<Arc<DeviceMotionProfile>, String>;

/// Причина для серии, открытой без профиля движения (тесты ядра, которым совмещение не нужно).
#[cfg(test)]
pub const MOTION_PROFILE_NOT_CONFIGURED: &str = "профиль движения не задан (аргумент --motion-profile)";

/// Читает и проверяет файл профиля движения. Ошибка — текст для окна (путь и причина).
pub fn load_motion_profile(path: &Path) -> LoadedMotionProfile {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("профиль движения {} не прочитан: {error}", path.display()))?;
    DeviceMotionProfile::parse(&text)
        .map(Arc::new)
        .map_err(|error| format!("профиль движения {}: {error}", path.display()))
}

/// Всё, что вид знает о движении камеры одной серии.
pub struct SeriesMotion {
    estimator: MotionEstimator,
    stream: StreamKey,
    /// Статический чёрный по квадрату 2×2 — запасной, когда у кадра нет динамического.
    static_black_level: [f32; 4],
    white: LumaWhite,
    /// Полезная область кадра в пикселях буфера: её мозаика и идёт в пирамиду.
    valid_area: PixelRect,
}

impl SeriesMotion {
    /// Строит геометрию камеры серии из профиля. `epoch` — поколение потока: у серии оно одно (память совмещения
    /// другой серии чужая).
    pub fn build(
        profile: &LoadedMotionProfile,
        manifest: &SeriesManifest,
        shading: ShadingPolicy,
        epoch: StreamEpoch,
    ) -> Result<Self, AlignmentUnavailable> {
        let profile = profile
            .as_ref()
            .map_err(|reason| AlignmentUnavailable::ProfileNotLoaded(reason.clone()))?;
        if shading == ShadingPolicy::OffForCrop {
            return Err(AlignmentUnavailable::UnsupportedLayout(
                "серия записана вырезкой: геометрия камеры (ось, фокус) относится к полному кадру".to_owned(),
            ));
        }
        let passport = manifest
            .stream
            .clone()
            .into_passport()
            .map_err(|error| AlignmentUnavailable::Geometry(format!("паспорт потока серии: {error}")))?;
        let valid = passport.valid_area;
        // Полезная область может начинаться не в углу буфера: её начало уходит в пирамиду (`MosaicOrigin`), и
        // пирамида, ось камеры и переносы модуля живут в одних координатах буфера. Нечётное начало сдвинуло бы
        // квадрат 2×2 мозаики (другой цвет в его углу), нечётный размер не сложился бы в квадраты.
        let all_even = [valid.left, valid.top, valid.size.width, valid.size.height]
            .iter()
            .all(|value| value.is_multiple_of(2));
        if !all_even {
            return Err(AlignmentUnavailable::UnsupportedLayout(format!(
                "полезная область ({}, {}) {}×{} не кратна квадрату 2×2",
                valid.left, valid.top, valid.size.width, valid.size.height
            )));
        }
        let camera = passport.camera.to_string();
        // Поправка часов гироскопа камеры приходит вместе с геометрией (она часть профиля камеры).
        let geometry = profile
            .geometry_for(
                &camera,
                &StreamGeometryFacts {
                    sensor_orientation: passport.sensor_orientation,
                    valid_area: valid,
                    sensor_area: passport.sensor_area,
                },
            )
            .map_err(|error| match error {
                camera_motion::MotionProfileLookupError::CameraNotInProfile { camera } => {
                    AlignmentUnavailable::CameraNotInProfile(camera)
                }
                other => AlignmentUnavailable::Geometry(other.to_string()),
            })?;
        let levels = passport.static_levels;
        let white = LumaWhite::from_sensor_levels(levels.white_level, levels.black_level_pattern).ok_or_else(|| {
            AlignmentUnavailable::Geometry(format!(
                "белый {} не выше чёрного {:?}",
                levels.white_level, levels.black_level_pattern
            ))
        })?;
        let estimator = MotionEstimator::new(MotionConfig::default(), geometry)
            .map_err(|error| AlignmentUnavailable::Geometry(format!("настройки модуля движения: {error}")))?;
        Ok(Self {
            estimator,
            stream: StreamKey {
                camera: passport.camera,
                epoch,
            },
            // Порядок чёрного в паспорте — по квадрату 2×2 построчно: тот же, что ждёт `MosaicView`.
            static_black_level: levels.black_level_pattern.map(|level| level as f32),
            white,
            valid_area: valid,
        })
    }

    /// Оценщик движения камеры серии.
    pub fn estimator(&self) -> &MotionEstimator {
        &self.estimator
    }

    /// Белое уровня 0 пирамиды. Статическое: оно нормирует только картинку вида (доли белого), а пирамида
    /// для совмещения строится от чёрного кадра (см. [`Self::frame_black_level`]).
    pub fn white(&self) -> LumaWhite {
        self.white
    }

    /// Чёрный кадра по правилу продукта (`isp_model::sensor::SensorDescription::frame_levels`): динамический из
    /// результата запроса точнее для этого кадра, без него — статический из характеристик. То же правило у
    /// замера `motion-calibration`, поэтому стенд и замер строят одну и ту же пирамиду яркости.
    pub fn frame_black_level(&self, passport: &RawFramePassport) -> [f32; 4] {
        passport
            .capture
            .details()
            .and_then(|details| details.color.dynamic_black_level)
            .unwrap_or(self.static_black_level)
    }

    /// Мозаика полезной области из отсчётов области кадра `region_samples` (плотных, `region_rect` в пикселях
    /// буфера): срез начинается с первого отсчёта полезной области, шаг строки — ширина области, копии нет.
    /// `None` — полезная область не лежит внутри области кадра.
    pub fn mosaic_view<'a>(
        &self,
        region_samples: &'a [u16],
        region_rect: PixelRect,
        black_level: [f32; 4],
    ) -> Option<MosaicView<'a>> {
        let valid = self.valid_area;
        let offset_x = valid.left.checked_sub(region_rect.left)?;
        let offset_y = valid.top.checked_sub(region_rect.top)?;
        let fits = offset_x + valid.size.width <= region_rect.size.width
            && offset_y + valid.size.height <= region_rect.size.height;
        if !fits {
            return None;
        }
        let start = offset_y as usize * region_rect.size.width as usize + offset_x as usize;
        Some(MosaicView {
            samples: region_samples.get(start..)?,
            width: valid.size.width,
            height: valid.size.height,
            row_stride: region_rect.size.width,
            black_level,
            origin: MosaicOrigin {
                left: valid.left,
                top: valid.top,
            },
        })
    }

    /// Настройки совмещения модуля (под них строится пирамида).
    pub fn image_config(&self) -> &ImageAlignConfig {
        &self.estimator.config().image
    }

    /// Наибольшая дыра гироскопа, которую модуль ещё не считает дырой.
    pub fn gyro_max_gap(&self) -> Duration {
        self.estimator.config().gyro.max_gap
    }

    /// Поправка часов гироскопа камеры (из профиля): на неё сдвинуто время кадра в шкале гироскопа.
    pub fn clock_offset(&self) -> ClockOffset {
        self.estimator.geometry().clock_offset()
    }

    /// Метка кадра для модуля: поток и время экспозиции из паспорта. Нет выдержки или перекоса затвора — исход.
    pub fn stamp_of(&self, passport: &RawFramePassport) -> Result<FrameStamp, AlignmentUnavailable> {
        let result = passport.capture.details().map(|details| &details.result);
        let timing = FrameTiming::from_passport(PassportTimingFields {
            exposure_start: passport.sensor_timestamp,
            exposure: result.and_then(|result| result.exposure_time),
            readout_skew: result.and_then(|result| result.rolling_shutter_skew),
            rows: self.valid_area.size.height,
        })
        .map_err(AlignmentUnavailable::TimingIncomplete)?;
        Ok(FrameStamp {
            stream: self.stream.clone(),
            timing,
        })
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod setup_tests;
