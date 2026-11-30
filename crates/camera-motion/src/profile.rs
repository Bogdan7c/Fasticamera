//! Профиль движения устройства: фокус, ось, направление, стабилизация и сдвиг часов гироскопа по
//! камерам — файл `device-profiles/<устройство>/camera-motion.json` (схема
//! [`MOTION_PROFILE_SCHEMA`]). Модуль — единственный владелец этого формата (чтение и проверка).
//!
//! Зачем свой файл, а не калибровка Camera2: у ширика ось в `intrinsicCalibration` неверна для
//! RAW-буфера (13b), у фронта калибровка — заглушка, а включена ли стабилизация и каков сдвиг
//! часов, телефон не говорит вовсе. Числа — в пикселях АКТИВНОЙ области сенсора (как калибровка
//! Camera2); в пиксели буфера их переводит [`DeviceMotionProfile::geometry_for`] по полезной
//! области потока (биннинг и центральная полоса 16:9 учитываются).

use camera_contract::geometry::{PixelRect, SensorOrientation};
use camera_contract::ids::LensFacing;
use camera_contract::lens_shading::ValidAreaOnSensor;
use serde::{Deserialize, Serialize};

use crate::geometry::{CameraGeometry, CameraGeometrySpec, GeometryError, GyroAxes, OpticalStabilization};
use crate::units::{BufferPoint, ClockOffset};

/// Схема файла профиля движения.
pub const MOTION_PROFILE_SCHEMA: &str = "fasticamera.camera-motion/1";

/// Направление камеры в файле (словарь `LensFacing` не разбирается из JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileFacing {
    Back,
    Front,
}

impl ProfileFacing {
    fn lens_facing(self) -> LensFacing {
        match self {
            Self::Back => LensFacing::Back,
            Self::Front => LensFacing::Front,
        }
    }
}

/// Одна камера профиля.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraMotionEntry {
    /// ID камеры Camera2 (`"2"` — основная и т.д.).
    pub camera: String,
    pub facing: ProfileFacing,
    /// Фокус в пикселях активной области.
    pub focal_px: f64,
    /// Оптическая ось в пикселях активной области `[x, y]`.
    pub principal_point_px: [f64; 2],
    pub stabilization: OpticalStabilization,
    /// Поправка часов гироскопа к меткам кадра, нс (см. [`ClockOffset`]).
    pub clock_offset_ns: i64,
    /// Откуда числа этой камеры (сессия, замер, допущение) — для честности отчёта.
    pub source: String,
}

/// Профиль движения устройства.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceMotionProfile {
    pub schema: String,
    /// Модель устройства, как в манифесте серии (`environment.device`).
    pub device: String,
    pub cameras: Vec<CameraMotionEntry>,
}

/// Файл профиля не годен.
#[derive(Debug, thiserror::Error)]
pub enum MotionProfileError {
    #[error("профиль движения не разобран: {0}")]
    Malformed(String),
    #[error("схема профиля «{found}», ожидалась «{MOTION_PROFILE_SCHEMA}»")]
    WrongSchema { found: String },
    #[error("камера {camera} описана в профиле дважды")]
    DuplicateCamera { camera: String },
}

/// Геометрию камеры из профиля получить нельзя.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum MotionProfileLookupError {
    #[error("камеры {camera} нет в профиле движения")]
    CameraNotInProfile { camera: String },
    #[error("полезная область потока пуста: {valid_area:?}")]
    EmptyArea { valid_area: PixelRect },
    #[error(transparent)]
    Geometry(#[from] GeometryError),
}

/// Что нужно знать о потоке, чтобы перевести профиль в пиксели буфера.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamGeometryFacts {
    pub sensor_orientation: SensorOrientation,
    /// Полезная область буфера.
    pub valid_area: PixelRect,
    /// Где эта область лежит на сенсоре (в пикселях активной области).
    pub sensor_area: ValidAreaOnSensor,
}

impl DeviceMotionProfile {
    /// Разбирает и проверяет файл профиля.
    pub fn parse(text: &str) -> Result<Self, MotionProfileError> {
        let profile: Self =
            serde_json::from_str(text).map_err(|error| MotionProfileError::Malformed(error.to_string()))?;
        if profile.schema != MOTION_PROFILE_SCHEMA {
            return Err(MotionProfileError::WrongSchema { found: profile.schema });
        }
        for (index, entry) in profile.cameras.iter().enumerate() {
            if profile.cameras[..index]
                .iter()
                .any(|earlier| earlier.camera == entry.camera)
            {
                return Err(MotionProfileError::DuplicateCamera {
                    camera: entry.camera.clone(),
                });
            }
        }
        Ok(profile)
    }

    /// Запись камеры, если она есть.
    pub fn camera(&self, camera: &str) -> Option<&CameraMotionEntry> {
        self.cameras.iter().find(|entry| entry.camera == camera)
    }

    /// Геометрия камеры в пикселях буфера данного потока вместе с поправкой часов гироскопа этой
    /// камеры — единственный путь получить поправку часов из профиля, чтобы её нельзя было забыть.
    pub fn geometry_for(
        &self,
        camera: &str,
        stream: &StreamGeometryFacts,
    ) -> Result<CameraGeometry, MotionProfileLookupError> {
        let entry = self
            .camera(camera)
            .ok_or_else(|| MotionProfileLookupError::CameraNotInProfile {
                camera: camera.to_owned(),
            })?;
        let area = stream.sensor_area.rect;
        let valid = stream.valid_area;
        if area.size.width == 0 || area.size.height == 0 || valid.size.width == 0 || valid.size.height == 0 {
            return Err(MotionProfileLookupError::EmptyArea { valid_area: valid });
        }
        // Пикселей буфера в одном пикселе активной области (меньше 1 при биннинге).
        let scale_x = f64::from(valid.size.width) / f64::from(area.size.width);
        let scale_y = f64::from(valid.size.height) / f64::from(area.size.height);
        let principal_point = BufferPoint::new(
            f64::from(valid.left) + (entry.principal_point_px[0] - f64::from(area.left)) * scale_x,
            f64::from(valid.top) + (entry.principal_point_px[1] - f64::from(area.top)) * scale_y,
        );
        // Фокус в пикселях буфера: средний масштаб (пиксель сенсора квадратный).
        let focal_px = entry.focal_px * (scale_x + scale_y) / 2.0;
        let axes = GyroAxes::derived(stream.sensor_orientation, entry.facing.lens_facing());
        Ok(CameraGeometry::new(CameraGeometrySpec {
            focal_px,
            principal_point,
            gyro_axes: axes,
            stabilization: entry.stabilization,
            clock_offset: ClockOffset::from_nanos(entry.clock_offset_ns),
        })?)
    }
}

#[cfg(test)]
#[path = "profile_tests.rs"]
mod profile_tests;
