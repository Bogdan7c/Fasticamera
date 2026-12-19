//! Подставная камера: кадры с байтами и полным ответом, паспорт потока, реестр буферов.
//!
//! Байты кадра детерминированы (зависят от номера кадра и «соли» камеры), поэтому тест сверяет записанное в
//! сцене побитово с тем, что камера отдала.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{CaptureColorHints, FrameCaptureDetails, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::raw_metadata::FullCaptureResult;
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use raw_frame_stream::{ProducerFrame, RawFrameLease, ReleaseFences};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

/// Метка сенсора кадра 0: 10 с после загрузки.
pub const FIRST_TIMESTAMP_NANOS: i64 = 10_000_000_000;
/// Шаг меток сенсора: 60 к/с (16 666 667 нс).
pub const FRAME_STEP_NANOS: i64 = 16_666_667;
/// Размер буфера теста: ширина кратна 4 (RAW10), шаг строки с запасом сверх 5 байт на 4 пикселя.
pub const BUFFER_SIZE: PixelSize = PixelSize::new(64, 48);
pub const ROW_STRIDE_BYTES: u32 = 96;
pub const BUFFER_BYTES: usize = ROW_STRIDE_BYTES as usize * 48;
/// Камера, чей кадр немного больше обычного (как основная против сверхширика на телефоне).
pub const SLIGHTLY_LARGER_CAMERA: &str = "4";
/// Камера, чей кадр больше обычного вдвое.
pub const TWICE_LARGER_CAMERA: &str = "5";

/// Размер буфера камеры: у всех обычный, кроме двух камер с кадром крупнее.
pub fn buffer_size_of(camera: &str) -> PixelSize {
    match camera {
        SLIGHTLY_LARGER_CAMERA => PixelSize::new(BUFFER_SIZE.width, 52),
        TWICE_LARGER_CAMERA => PixelSize::new(BUFFER_SIZE.width, 96),
        _ => BUFFER_SIZE,
    }
}

/// Метка сенсора кадра `frame` камеры со сдвигом `offset_nanos` (у второй камеры метки чуть другие).
pub fn timestamp_of(frame: u64, offset_nanos: i64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + offset_nanos + FRAME_STEP_NANOS * frame as i64)
}

/// Детерминированные байты кадра высотой `height` строк: зависят от кадра, позиции (в том числе от хвоста строки) и соли
/// камеры.
pub fn bytes_of_frame(frame: u64, salt: u8, height: u32) -> Vec<u8> {
    (0..(ROW_STRIDE_BYTES * height) as usize)
        .map(|position| {
            (position as u8)
                .wrapping_mul(31)
                .wrapping_add((frame as u8).wrapping_mul(7))
                .wrapping_add(salt)
        })
        .collect()
}

/// Полный ответ камеры на кадр: по байтам видно, чей он.
pub fn full_result_bytes(frame: u64, salt: u8) -> Vec<u8> {
    let mut bytes = format!("full-result frame={frame} salt={salt};").into_bytes();
    bytes.extend((0..64u8).map(|index| index.wrapping_mul(salt.wrapping_add(3))));
    bytes
}

/// Подставной полный ответ камеры: отдаёт заранее заданные байты.
pub struct FakeFullResult(pub Vec<u8>);

impl FullCaptureResult for FakeFullResult {
    fn write_blob(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

/// Результат запроса камеры для кадра: по нему видно, чьи это метаданные.
pub fn capture_details_of(frame: u64, offset_nanos: i64) -> FrameCaptureDetails {
    FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(100 + frame as i64),
            sensor_timestamp: Some(timestamp_of(frame, offset_nanos)),
            exposure_time: Some(Duration::from_nanos(8_333_333)),
            sensitivity_iso: Some(100 + frame as u32),
            reported_frame_duration: None,
            rolling_shutter_skew: None,
            three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
        },
        color: CaptureColorHints::default(),
    }
}

/// Паспорт потока камеры `camera` (идентификатор — строка из латиницы и цифр).
pub fn stream_passport(camera: &str, frame_rate: u32) -> StreamPassport {
    let buffer_size = buffer_size_of(camera);
    StreamPassport {
        camera: camera_id(camera),
        raw_format: RawFormat::Raw10,
        buffer_size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: buffer_size,
        },
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(buffer_size),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(frame_rate).expect("частота допустима"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    }
}

/// Кадр камеры с байтами: указатель буфера — адрес собственных байт, по нему порт находит кадр.
pub struct CameraFrame {
    pub payload: Arc<Vec<u8>>,
}

// SAFETY: указатель указывает на кучу `Vec`, которым владеет `Arc` внутри кадра; пока кадр жив
// (до `return_to_producer`), байты на месте и не двигаются.
unsafe impl ProducerFrame for CameraFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        let pointer = NonNull::new(self.payload.as_ptr().cast_mut().cast::<c_void>()).expect("указатель байт кадра");
        // SAFETY: см. выше — байты живут, пока жив `self`.
        unsafe { BorrowedHardwareBuffer::from_raw(pointer) }
    }

    fn return_to_producer(self: Box<Self>, _release: ReleaseFences) {}
}

/// Реестр «указатель буфера → байты»: подставной аналог маппинга `AHardwareBuffer`.
#[derive(Default)]
pub struct BufferRegistry {
    buffers: Mutex<HashMap<usize, Arc<Vec<u8>>>>,
}

impl BufferRegistry {
    pub fn register(&self, payload: &Arc<Vec<u8>>) {
        self.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(payload.as_ptr() as usize, Arc::clone(payload));
    }

    pub fn bytes_behind(&self, lease: &RawFrameLease) -> Option<Arc<Vec<u8>>> {
        let pointer = lease.hardware_buffer().as_ptr().as_ptr() as usize;
        self.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&pointer)
            .cloned()
    }
}
