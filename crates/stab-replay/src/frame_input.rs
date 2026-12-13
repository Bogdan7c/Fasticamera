//! Запись `stab_input` → то, что телефон передал стабилизатору: вход кадра, гравитация, поле обработки.
//!
//! Запись хранит вход ПОСЛЕ подстановок из памяти потока (время, геометрия), поэтому повтору достаточно
//! собрать из неё те же типы, что собирал продукт, ничего не досчитывая.

use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::ids::{CameraId, LensFacing};
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameTiming, FrameTimingParts, GyroAxes,
    OpticalStabilization, StreamEpoch, StreamKey,
};
use frame_journal::record::{OisGeometry, StabInputRecord, StabLensFacing};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravityVector};
use thiserror::Error;
use video_stabilization::FrameStabilizationInput;

/// Запись нельзя превратить во вход стабилизатора.
#[derive(Debug, Error)]
pub enum InputBuildError {
    #[error("пустой идентификатор камеры")]
    EmptyCameraId,
    #[error("у записи принятого кадра нет геометрии камеры")]
    MissingGeometry,
    #[error("у записи принятого кадра нет отчёта о подаче (push)")]
    MissingPushReport,
    #[error("геометрия камеры: {0}")]
    Geometry(String),
    #[error("оси гироскопа: {0}")]
    GyroAxes(String),
    #[error("время кадра: {0}")]
    Timing(String),
    #[error("отрицательная длительность {field}: {nanos} нс")]
    NegativeDuration { field: &'static str, nanos: i64 },
}

/// Всё, что телефон передал стабилизатору при подаче одного кадра.
pub struct ReplayFrameInput {
    /// Вход кадра.
    pub frame: FrameStabilizationInput,
    /// Показание гравитации, переданное вместе с кадром.
    pub gravity: Option<GravitySample>,
    /// То, что передано `set_active_source_rect`: нет поля в записи — передано `None`.
    pub source_rect: Option<PixelRect>,
}

/// Прямоугольник `[x, y, w, h]` записи → тип контракта камеры.
fn rect_of(values: [u32; 4]) -> PixelRect {
    PixelRect {
        left: values[0],
        top: values[1],
        size: PixelSize::new(values[2], values[3]),
    }
}

/// Длительность из нс записи; отрицательная — ошибка, а не молчаливый ноль.
fn duration_of(field: &'static str, nanos: i64) -> Result<Duration, InputBuildError> {
    u64::try_from(nanos)
        .map(Duration::from_nanos)
        .map_err(|_| InputBuildError::NegativeDuration { field, nanos })
}

fn lens_facing_of(facing: StabLensFacing) -> LensFacing {
    match facing {
        StabLensFacing::Back => LensFacing::Back,
        StabLensFacing::Front => LensFacing::Front,
        StabLensFacing::External => LensFacing::External,
    }
}

/// Геометрия камеры из записи. Девять чисел осей лежат по строкам матрицы «устройство → камера».
fn geometry_of(record: &StabInputRecord) -> Result<CameraGeometry, InputBuildError> {
    let geometry = record.geometry.as_ref().ok_or(InputBuildError::MissingGeometry)?;
    let axes = geometry.gyro_axes;
    let matrix = [
        [axes[0], axes[1], axes[2]],
        [axes[3], axes[4], axes[5]],
        [axes[6], axes[7], axes[8]],
    ];
    let gyro_axes = GyroAxes::from_matrix(matrix).map_err(|error| InputBuildError::GyroAxes(error.to_string()))?;
    let stabilization = match geometry.ois {
        OisGeometry::Absent => OpticalStabilization::Absent,
        OisGeometry::ActiveUnreported => OpticalStabilization::ActiveUnreported,
    };
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: geometry.focal_px,
        principal_point: BufferPoint::new(geometry.principal[0], geometry.principal[1]),
        gyro_axes,
        stabilization,
        clock_offset: ClockOffset::from_nanos(geometry.clock_offset_ns),
    })
    .map_err(|error| InputBuildError::Geometry(error.to_string()))
}

/// Собирает вход стабилизатора из записи `stab_input` (только для записей с `ingest = pushed`).
pub fn build_frame_input(record: &StabInputRecord) -> Result<ReplayFrameInput, InputBuildError> {
    let camera = CameraId::new(record.stream.camera.as_str()).map_err(|_| InputBuildError::EmptyCameraId)?;
    let timing = FrameTiming::new(FrameTimingParts {
        exposure_start: SensorTimestamp::from_nanos(record.timing.exposure_start_ns),
        exposure: duration_of("exposure_ns", record.timing.exposure_ns)?,
        readout_skew: duration_of("readout_skew_ns", record.timing.readout_skew_ns)?,
        rows: record.timing.rows,
    })
    .map_err(|error| InputBuildError::Timing(error.to_string()))?;

    let frame = FrameStabilizationInput {
        frame_id: record.frame_id,
        stream: StreamKey {
            camera,
            epoch: StreamEpoch(record.stream.epoch),
        },
        geometry: geometry_of(record)?,
        valid_area: rect_of(record.valid_area),
        output_extent: PixelSize::new(record.output_extent[0], record.output_extent[1]),
        timing,
        // В продукте совмещение по картинке стабилизатору не подаётся (всегда `None`).
        image_alignment: None,
        user_zoom_crop: record.user_zoom_crop.map(rect_of),
        lens_facing: record.lens_facing.map(lens_facing_of),
    };
    let gravity = record.gravity.map(|gravity| GravitySample {
        time: BoottimeNanos::from_nanos(gravity.t_ns),
        vector: GravityVector {
            x: gravity.x,
            y: gravity.y,
            z: gravity.z,
        },
    });
    let source_rect = record.source_rect.map(rect_of);
    Ok(ReplayFrameInput {
        frame,
        gravity,
        source_rect,
    })
}
