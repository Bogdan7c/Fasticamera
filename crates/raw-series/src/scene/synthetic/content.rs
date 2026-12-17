//! Содержимое синтетической сцены: паспорт, кадры, ответы камеры, показания датчиков и звук.
//!
//! Всё здесь — чистые функции от номера или времени: одно и то же число всегда даёт одни и те же байты.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::capabilities::{LensShading, Rational, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::flash::{FlashModeEcho, FlashResult, FlashState};
use camera_contract::frame_passport::{
    CaptureColorHints, ColorCorrectionGains, FrameCaptureDetails, FrameCaptureMeta, FrameSequence,
    NoiseModelCoefficients, NoiseProfile, StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::lens_echo::{FocalLengthMm, LensResultEcho, OpticalStabilizationEcho};
use camera_contract::lens_shading::{LensShadingCalibrationState, NotCalibratedReason, ValidAreaOnSensor};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{AfState, LensState, RequestOrigin, SceneFlicker, ThreeAResultState};
use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravityVector};
use shell_contract::motion::{AngularVelocity, GyroSample};

use crate::layout::{BufferLayout, RegionRequest};
use crate::scene::audio_line::AudioFormat;
use crate::scene::recording::StreamSource;
use crate::scene::segment::SceneStream;

/// Чёрный и белый уровни RAW10.
const BLACK_LEVEL: u32 = 64;
const WHITE_LEVEL: u32 = 1023;
/// Звуковых кадров в блоке: 20 мс, как отдаёт телефон. Частота ниже телефонной, чтобы сцена весила мало.
pub(super) const AUDIO_BLOCK_FRAMES: u32 = AUDIO_SAMPLE_RATE_HZ / 50;
const AUDIO_SAMPLE_RATE_HZ: u32 = 8_000;

/// Темп синтетической камеры.
pub(super) struct SyntheticFrameRate {
    frames_per_second: u32,
    pub frame_interval_nanos: i64,
}

pub(super) const FRAME_RATE: SyntheticFrameRate = SyntheticFrameRate {
    frames_per_second: 60,
    frame_interval_nanos: 16_666_667,
};

/// Размер синтетического кадра RAW10. Ширина кратна 4, высота — 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticFrameLayout {
    pub width: u32,
    pub height: u32,
    /// Байты в конце строки сверх пикселей: у настоящего буфера шаг строки больше строки.
    pub row_padding_bytes: u32,
}

impl SyntheticFrameLayout {
    /// 16×8 пикселей: сцена в десятки кадров весит килобайты.
    pub const SMALL: Self = Self {
        width: 16,
        height: 8,
        row_padding_bytes: 4,
    };

    fn row_stride_bytes(self) -> u32 {
        self.width / 4 * 5 + self.row_padding_bytes
    }

    /// Длина кадра в файле.
    pub fn frame_length(self) -> u64 {
        u64::from(self.row_stride_bytes()) * u64::from(self.height)
    }

    fn buffer(self) -> BufferLayout {
        BufferLayout {
            format: RawFormat::Raw10,
            width: self.width,
            height: self.height,
            row_stride_bytes: self.row_stride_bytes(),
            buffer_bytes: self.frame_length(),
        }
    }

    /// Байты кадра: плавный градиент и светлый квадрат, который с каждым кадром сдвигается на пиксель.
    /// Движение видно глазом и годится совмещению кадров, а значения — настоящий RAW10 между уровнями.
    pub fn frame_bytes(self, stream: SceneStream, sequence: FrameSequence) -> Vec<u8> {
        let square_size = (self.width / 4).max(2);
        let square_left = (sequence.0 % u64::from(self.width)) as u32;
        let base = match stream {
            SceneStream::Main => 0,
            SceneStream::Secondary => 200,
        };
        let value_at = |column: u32, row: u32| {
            let inside = column.wrapping_sub(square_left) < square_size && row < square_size;
            let gradient = base + column * 300 / self.width + row * 200 / self.height;
            let level = if inside { 900 } else { BLACK_LEVEL + gradient };
            level.min(WHITE_LEVEL)
        };
        let mut bytes = Vec::with_capacity(self.frame_length() as usize);
        for row in 0..self.height {
            for group in (0..self.width).step_by(4) {
                let pixels = [0, 1, 2, 3].map(|within| value_at(group + within, row));
                // RAW10: четыре байта старших восьми бит, пятый — младшие пары бит всех четырёх пикселей.
                bytes.extend(pixels.map(|pixel| (pixel >> 2) as u8));
                let low_bits = pixels
                    .iter()
                    .enumerate()
                    .fold(0, |bits, (within, pixel)| bits | (pixel & 0b11) << (2 * within));
                bytes.push(low_bits as u8);
            }
            bytes.extend((0..self.row_padding_bytes).map(|_| 0xEE));
        }
        bytes
    }
}

/// Поток камеры `camera`: настоящий паспорт без калибровки виньетирования.
#[expect(
    clippy::expect_used,
    reason = "литералы генератора: пустое имя камеры или частота вне пределов — ошибка самого генератора"
)]
pub(super) fn stream_source(layout: SyntheticFrameLayout, camera: &str) -> StreamSource {
    let size = PixelSize::new(layout.width, layout.height);
    let passport = StreamPassport {
        camera: CameraId::new(camera).expect("имя камеры непустое"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(size),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Rggb,
        },
        static_levels: SensorLevels {
            black_level_pattern: [BLACK_LEVEL; 4],
            white_level: WHITE_LEVEL,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        lens_shading: LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera),
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(FRAME_RATE.frames_per_second).expect("частота в пределах"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    };
    StreamSource {
        passport: Arc::new(passport),
        buffer: layout.buffer(),
        regions: vec![RegionRequest::whole_buffer("full")],
    }
}

/// Полный ответ камеры: заполнены все поля, которые телефон умеет отдавать.
pub(super) fn capture_for(
    sequence: FrameSequence,
    sensor_timestamp: SensorTimestamp,
    origin: RequestOrigin,
) -> FrameCaptureMeta {
    let is_repeating = origin == RequestOrigin::Repeating;
    let exposure_stamp = if is_repeating {
        FrameExposureStamp::echoed(ExposureStamp::FromTarget {
            compensation: ExposureBias::NONE,
        })
    } else {
        FrameExposureStamp::echoed(ExposureStamp::Explicit)
    };
    let flash_fired = matches!(origin, RequestOrigin::FlashStill { .. });
    let noise = NoiseModelCoefficients {
        scale: 1.5e-4,
        offset: 2.25e-7,
    };
    let half = Rational {
        numerator: 1,
        denominator: 2,
    };
    FrameCaptureMeta::Paired(FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(1_000 + i64::try_from(sequence.0).unwrap_or(i64::MAX)),
            sensor_timestamp: Some(sensor_timestamp),
            exposure_time: Some(Duration::from_nanos(8_333_333)),
            sensitivity_iso: Some(400),
            reported_frame_duration: None,
            rolling_shutter_skew: Some(Duration::from_micros(13_660)),
            three_a: ThreeAResultState {
                af_state: Some(AfState::PassiveFocused),
                ae_state: None,
                lens_state: Some(LensState::Stationary),
                focus_distance_diopters: Some(0.734_567_9),
                scene_flicker: Some(SceneFlicker::Mains60Hz),
                flash: FlashResult {
                    mode: Some(if flash_fired {
                        FlashModeEcho::Single
                    } else {
                        FlashModeEcho::Off
                    }),
                    state: Some(if flash_fired {
                        FlashState::Fired
                    } else {
                        FlashState::Ready
                    }),
                },
                origin,
                exposure_stamp,
                request_ticket: is_repeating.then(|| RequestTicket::from_raw(1 + sequence.0 / 10)),
                lens_echo: LensResultEcho {
                    optical_stabilization: Some(OpticalStabilizationEcho::On),
                    focal_length: FocalLengthMm::new(5.59),
                },
            },
        },
        color: CaptureColorHints {
            dynamic_black_level: None,
            dynamic_white_level: None,
            color_gains: Some(ColorCorrectionGains([1.934_210_5, 1.0, 1.0, 1.612_903_2])),
            neutral_color_point: Some([half; 3]),
            noise_profile: Some(NoiseProfile([noise; 4])),
        },
    })
}

/// Качание между −1 и +1 с периодом `period_nanos`: треугольник. Синус дал бы разные последние биты на разных
/// машинах (его считает системная библиотека), а сцена обязана выходить одинаковой байт в байт.
fn sway(time_nanos: i64, period_nanos: i64) -> f32 {
    let phase = time_nanos.rem_euclid(period_nanos) as f64 / period_nanos as f64;
    (1.0 - 4.0 * (phase - 0.5).abs()) as f32
}

/// Гироскоп: качания рукой вокруг трёх осей.
pub(super) fn gyro_at(time_nanos: i64) -> GyroSample {
    GyroSample {
        time: BoottimeNanos::from_nanos(time_nanos),
        velocity: AngularVelocity {
            x_rad_per_s: 0.12 * sway(time_nanos, 1_300_000_000),
            y_rad_per_s: 0.08 * sway(time_nanos, 2_100_000_000),
            z_rad_per_s: 0.02 * sway(time_nanos, 900_000_000),
        },
    }
}

/// Гравитация: телефон в портрете, слегка покачивается.
pub(super) fn gravity_at(time_nanos: i64) -> GravitySample {
    GravitySample {
        time: BoottimeNanos::from_nanos(time_nanos),
        vector: GravityVector {
            x: 0.3 * sway(time_nanos, 3_100_000_000),
            y: 9.8,
            z: 0.1,
        },
    }
}

pub(super) fn audio_format() -> AudioFormat {
    AudioFormat {
        encoding: AudioSampleEncoding::Pcm16Le,
        sample_rate_hz: AUDIO_SAMPLE_RATE_HZ,
        channel_count: 2,
        backend: AudioActualBackend::AAudioUnprocessed,
        source: AudioInputSource::BuiltIn,
    }
}

/// Блок звука: пила, у правого канала вдвое тише.
pub(super) fn audio_block(first_frame: u64) -> Vec<u8> {
    (0..u64::from(AUDIO_BLOCK_FRAMES))
        .flat_map(|within| {
            let saw = ((first_frame + within) % 109) as i16 * 200 - 10_800;
            [saw, saw / 2]
        })
        .flat_map(i16::to_le_bytes)
        .collect()
}
