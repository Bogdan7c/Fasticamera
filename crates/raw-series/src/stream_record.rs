//! Запись паспорта потока в манифест — со ВСЕЙ калибровкой виньетирования.
//!
//! `StreamPassport::serialize` в отчётах пишет калибровку виньетирования краткой сводкой
//! (без точек сетки). Для серии этого мало: стенд на ПК обязан получить ту же калибровку,
//! что видел ISP телефона, иначе шумодав и коррекция виньетирования разойдутся. Поэтому серия
//! хранит [`StreamPassportRecord`] — те же поля паспорта, но калибровка с полной сеткой.
//!
//! Защита от забытых полей: переходы туда и обратно разбирают структуру БЕЗ `..`, так что новое
//! поле в `StreamPassport` ломает компиляцию здесь, а не тихо теряется в файле.

use std::sync::Arc;

use camera_contract::capabilities::{ColorCalibrationSet, SensorLevels, VendorProcessingFlags};
use camera_contract::frame_passport::StreamPassport;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::lens_shading::{
    GAIN_CHANNELS, InvalidGainGrid, LensShadingCalibration, LensShadingCalibrationState, LensShadingGainGrid,
    NotCalibratedReason, ValidAreaOnSensor,
};
use camera_contract::raw_format::{MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use serde::{Deserialize, Serialize};

/// Калибровка виньетирования в файле серии: сетка записана целиком.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum LensShadingRecord {
    Calibrated {
        camera: CameraId,
        active_array: PixelSize,
        grid_columns: u32,
        grid_rows: u32,
        /// Точки по строкам, в каждой `[R, G_even, G_odd, B]`.
        points: Vec<[f32; GAIN_CHANNELS]>,
    },
    NotCalibrated {
        reason: NotCalibratedReason,
    },
}

impl LensShadingRecord {
    fn from_state(state: &LensShadingCalibrationState) -> Self {
        match state {
            LensShadingCalibrationState::Calibrated(calibration) => Self::Calibrated {
                camera: calibration.camera.clone(),
                active_array: calibration.active_array,
                grid_columns: calibration.grid.columns(),
                grid_rows: calibration.grid.rows(),
                points: calibration.grid.points().to_vec(),
            },
            LensShadingCalibrationState::NotCalibrated(reason) => Self::NotCalibrated { reason: *reason },
        }
    }

    fn into_state(self) -> Result<LensShadingCalibrationState, InvalidGainGrid> {
        match self {
            Self::Calibrated {
                camera,
                active_array,
                grid_columns,
                grid_rows,
                points,
            } => {
                // Сетка проходит ту же проверку, что и при создании в камере: испорченный файл не
                // превратится в калибровку с усилением < 1 или NaN.
                let grid = LensShadingGainGrid::new(grid_columns, grid_rows, points)?;
                Ok(LensShadingCalibrationState::Calibrated(Arc::new(
                    LensShadingCalibration {
                        camera,
                        active_array,
                        grid,
                    },
                )))
            }
            Self::NotCalibrated { reason } => Ok(LensShadingCalibrationState::NotCalibrated(reason)),
        }
    }
}

/// Паспорт потока в файле серии (см. модуль).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamPassportRecord {
    pub camera: CameraId,
    pub raw_format: RawFormat,
    pub buffer_size: PixelSize,
    pub readout: ReadoutAspect,
    pub valid_area: PixelRect,
    pub sensor_area: ValidAreaOnSensor,
    pub mosaic: MosaicPattern,
    pub static_levels: SensorLevels,
    pub vendor_processing: VendorProcessingFlags,
    pub lens_shading: LensShadingRecord,
    pub sensor_orientation: SensorOrientation,
    pub frame_rate: TargetFrameRate,
    pub frame_rate_mechanism: FrameRateMechanism,
    pub color_calibration: Vec<ColorCalibrationSet>,
}

impl StreamPassportRecord {
    /// Записываемый вид паспорта потока.
    pub fn from_passport(passport: &StreamPassport) -> Self {
        let StreamPassport {
            camera,
            raw_format,
            buffer_size,
            readout,
            valid_area,
            sensor_area,
            mosaic,
            static_levels,
            vendor_processing,
            lens_shading,
            sensor_orientation,
            frame_rate,
            frame_rate_mechanism,
            color_calibration,
        } = passport;
        Self {
            camera: camera.clone(),
            raw_format: *raw_format,
            buffer_size: *buffer_size,
            readout: *readout,
            valid_area: *valid_area,
            sensor_area: *sensor_area,
            mosaic: *mosaic,
            static_levels: *static_levels,
            vendor_processing: *vendor_processing,
            lens_shading: LensShadingRecord::from_state(lens_shading),
            sensor_orientation: *sensor_orientation,
            frame_rate: *frame_rate,
            frame_rate_mechanism: *frame_rate_mechanism,
            color_calibration: color_calibration.clone(),
        }
    }

    /// Паспорт потока «как видел бы ISP». Ошибка — сетка калибровки в файле испорчена.
    pub fn into_passport(self) -> Result<StreamPassport, InvalidGainGrid> {
        let Self {
            camera,
            raw_format,
            buffer_size,
            readout,
            valid_area,
            sensor_area,
            mosaic,
            static_levels,
            vendor_processing,
            lens_shading,
            sensor_orientation,
            frame_rate,
            frame_rate_mechanism,
            color_calibration,
        } = self;
        Ok(StreamPassport {
            camera,
            raw_format,
            buffer_size,
            readout,
            valid_area,
            sensor_area,
            mosaic,
            static_levels,
            vendor_processing,
            lens_shading: lens_shading.into_state()?,
            sensor_orientation,
            frame_rate,
            frame_rate_mechanism,
            color_calibration,
        })
    }
}
