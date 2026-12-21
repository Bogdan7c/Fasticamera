//! Содержимое синтетической сцены: паспорт, кадры, ответы камеры, показания датчиков и звук.
//!
//! Всё здесь — чистые функции от номера или времени: одно и то же число всегда даёт одни и те же байты.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::capabilities::{ColorCalibrationSet, LensShading, Rational, SensorLevels, VendorProcessingFlags};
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

use crate::layout::{BufferLayout, RegionRequest};
use crate::scene::audio_line::AudioFormat;
use crate::scene::recording::StreamSource;
use crate::scene::segment::SceneStream;
use crate::scene::sensor::{SensorDescriptor, SensorKind, SensorReporting, SensorSample, SensorValues};

/// Чёрный и белый уровни RAW10.
const BLACK_LEVEL: u32 = 64;
pub(super) const WHITE_LEVEL: u32 = 1023;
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
        pack_raw10(self, value_at)
    }
}

/// Упаковывает мозаику `value_at(столбец, строка)` в буфер RAW10 с дополнением строк.
pub(super) fn pack_raw10(layout: SyntheticFrameLayout, value_at: impl Fn(u32, u32) -> u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(layout.frame_length() as usize);
    for row in 0..layout.height {
        for group in (0..layout.width).step_by(4) {
            let pixels = [0, 1, 2, 3].map(|within| value_at(group + within, row));
            // RAW10: четыре байта старших восьми бит, пятый — младшие пары бит всех четырёх пикселей.
            bytes.extend(pixels.map(|pixel| (pixel >> 2) as u8));
            let low_bits = pixels
                .iter()
                .enumerate()
                .fold(0, |bits, (within, pixel)| bits | (pixel & 0b11) << (2 * within));
            bytes.push(low_bits as u8);
        }
        bytes.extend((0..layout.row_padding_bytes).map(|_| 0xEE));
    }
    bytes
}

/// Поток камеры `camera`: настоящий паспорт без калибровки виньетирования.
#[expect(
    clippy::expect_used,
    reason = "литералы генератора: пустое имя камеры или частота вне пределов — ошибка самого генератора"
)]
pub(super) fn stream_source(
    layout: SyntheticFrameLayout,
    camera: &str,
    active_array: PixelSize,
    color_calibration: Vec<ColorCalibrationSet>,
) -> StreamSource {
    let size = PixelSize::new(layout.width, layout.height);
    let passport = StreamPassport {
        camera: CameraId::new(camera).expect("имя камеры непустое"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(active_array),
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
        color_calibration,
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

/// Числа показания; в генераторе их всегда меньше предела.
#[expect(
    clippy::expect_used,
    reason = "литералы генератора: больше шестнадцати чисел — ошибка самого генератора"
)]
fn values(numbers: &[f32]) -> SensorValues {
    SensorValues::from_slice(numbers).expect("в показании генератора не больше шестнадцати чисел")
}

/// Показание из трёх чисел.
pub(super) fn triple(time_nanos: i64, x: f32, y: f32, z: f32) -> SensorSample {
    SensorSample {
        time: BoottimeNanos::from_nanos(time_nanos),
        values: SensorValues::triple(x, y, z),
    }
}

/// Гироскоп: качания рукой вокруг трёх осей, рад/с.
pub(super) fn gyro_at(time_nanos: i64) -> SensorSample {
    triple(
        time_nanos,
        0.12 * sway(time_nanos, 1_300_000_000),
        0.08 * sway(time_nanos, 2_100_000_000),
        0.02 * sway(time_nanos, 900_000_000),
    )
}

/// Гравитация: телефон в портрете, слегка покачивается, м/с².
pub(super) fn gravity_at(time_nanos: i64) -> SensorSample {
    triple(time_nanos, 0.3 * sway(time_nanos, 3_100_000_000), 9.8, 0.1)
}

/// Акселерометр: гравитация плюс дрожь руки, м/с².
pub(super) fn accelerometer_at(time_nanos: i64) -> SensorSample {
    triple(
        time_nanos,
        0.05 * sway(time_nanos, 410_000_000),
        9.8 + 0.2 * sway(time_nanos, 530_000_000),
        0.1 + 0.04 * sway(time_nanos, 290_000_000),
    )
}

/// Необработанный гироскоп: те же качания плюс постоянное смещение нуля, затем сама оценка смещения.
pub(super) fn gyro_uncalibrated_from(calibrated: SensorSample) -> SensorSample {
    let time_nanos = calibrated.time.as_nanos();
    let bias = [0.003, -0.0015, 0.0007];
    let [x, y, z] = [0, 1, 2].map(|axis| calibrated.values.as_slice()[axis] + bias[axis]);
    uncalibrated(time_nanos, [x, y, z], bias)
}

/// Необработанный акселерометр: ускорение плюс смещение нуля, затем оценка смещения.
pub(super) fn accelerometer_uncalibrated_at(time_nanos: i64) -> SensorSample {
    let bias = [0.02, 0.03, -0.01];
    let calibrated = accelerometer_at(time_nanos);
    let [x, y, z] = [0, 1, 2].map(|axis| calibrated.values.as_slice()[axis] + bias[axis]);
    uncalibrated(time_nanos, [x, y, z], bias)
}

fn uncalibrated(time_nanos: i64, measured: [f32; 3], bias: [f32; 3]) -> SensorSample {
    let numbers = [measured[0], measured[1], measured[2], bias[0], bias[1], bias[2]];
    SensorSample {
        time: BoottimeNanos::from_nanos(time_nanos),
        // Шесть чисел всегда помещаются: предел — шестнадцать.
        values: values(&numbers),
    }
}

/// Датчик света у задней камеры (производитель): освещённость и три цветовых канала. Меняется медленно.
pub(super) fn rear_light_at(time_nanos: i64) -> SensorSample {
    let level = 320.0 + 40.0 * sway(time_nanos, 2_700_000_000);
    let numbers = [level, level * 0.9, level * 0.8, level * 0.6];
    SensorSample {
        time: BoottimeNanos::from_nanos(time_nanos),
        values: values(&numbers),
    }
}

/// Описание датчика, каким его отдала бы платформа.
pub fn sensor_descriptor(kind: SensorKind, requested_rate_hz: Option<f32>) -> SensorDescriptor {
    let (name, string_type, platform_type, value_count) = match kind {
        SensorKind::Gyroscope => ("Синтетический гироскоп", "android.sensor.gyroscope", 4, 3),
        SensorKind::Gravity => ("Синтетическая гравитация", "android.sensor.gravity", 9, 3),
        SensorKind::Accelerometer => ("Синтетический акселерометр", "android.sensor.accelerometer", 1, 3),
        SensorKind::GyroscopeUncalibrated => (
            "Синтетический необработанный гироскоп",
            "android.sensor.gyroscope_uncalibrated",
            16,
            6,
        ),
        SensorKind::AccelerometerUncalibrated => (
            "Синтетический необработанный акселерометр",
            "android.sensor.accelerometer_uncalibrated",
            35,
            6,
        ),
        SensorKind::Vendor => (
            "Синтетический свет у задней камеры",
            "com.synthetic.sensor.rear_light",
            33_171_100,
            4,
        ),
    };
    SensorDescriptor {
        kind,
        name: name.to_owned(),
        vendor: "Synthetic Devices".to_owned(),
        platform_type,
        platform_string_type: string_type.to_owned(),
        // Датчик производителя «не сообщает» версию и предел, как NDK; остальные описаны полностью.
        version: (kind != SensorKind::Vendor).then_some(1),
        // Гравитация приложения вычислена, шаг у неё не сообщается (как в приложении); остальные описаны полностью.
        resolution: (kind != SensorKind::Gravity).then_some(0.001_220_703_1),
        max_range: (kind != SensorKind::Vendor).then_some(1_000.0),
        min_delay_us: Some(2_500),
        requested_rate_hz,
        value_count,
        reporting_mode: Some(if kind == SensorKind::Vendor {
            SensorReporting::OnChange
        } else {
            SensorReporting::Continuous
        }),
        is_wake_up: Some(false),
        fifo_max_events: (kind != SensorKind::Vendor).then_some(3_000),
        fifo_reserved_events: Some(0),
    }
}

/// Хвосты капель: слово из ключа сборки (тег), тип записи и число элементов. Раскладка — `FORMAT.md`.
const BLOB_MAGIC: &[u8; 4] = b"FCMD";
const BLOB_VERSION: u8 = 1;
/// Типы записей капли.
const TYPE_INT32: u8 = 1;
const TYPE_FLOAT: u8 = 2;
const TYPE_INT64: u8 = 3;
const TYPE_RATIONAL: u8 = 5;

/// Собирает каплю в документированной раскладке: заголовок и записи `(тег, тип, число элементов, байты)`.
fn blob(entries: &[(u32, u8, u32, Vec<u8>)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(BLOB_MAGIC);
    bytes.extend_from_slice(&[BLOB_VERSION, 0, 0, 0]);
    bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (tag, entry_type, count, payload) in entries {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.push(*entry_type);
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes.extend_from_slice(payload);
    }
    bytes
}

fn int32_bytes(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_le_bytes()).collect()
}

fn float_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_le_bytes()).collect()
}

/// Полный ответ камеры на кадр: числа зависят от потока и номера, поэтому подмена капли другого кадра видна.
pub fn raw_result_blob(stream: SceneStream, sequence: FrameSequence) -> Vec<u8> {
    let salt = match stream {
        SceneStream::Main => 0,
        SceneStream::Secondary => 1,
    };
    let low = (sequence.0 & 0x7fff_ffff) as i32;
    blob(&[
        (0x0000_000f, TYPE_INT32, 1, int32_bytes(&[low + salt])),
        (
            0x0001_0004,
            TYPE_INT64,
            1,
            (sequence.0 as i64 * 1_000 + i64::from(salt)).to_le_bytes().to_vec(),
        ),
        (
            0x0001_0007,
            TYPE_FLOAT,
            2,
            float_bytes(&[0.5 + salt as f32, 1.0e-3 * (low as f32)]),
        ),
        (0x8000_0001, TYPE_RATIONAL, 1, int32_bytes(&[low, 16])),
        // Запись производителя: байты без смысла для нас, главное — что они доезжают целыми.
        (0x8001_0002, 0, 5, vec![0xDE, 0xAD, 0xBE, 0xEF, salt as u8]),
    ])
}

/// Описание камеры целиком: вид чуть богаче капли ответа, одно и то же для одного имени камеры.
pub fn camera_description_blob(camera: &str) -> Vec<u8> {
    let seed = camera.bytes().map(i32::from).sum::<i32>();
    let features: Vec<i32> = (0..40).map(|index| seed * 31 + index).collect();
    blob(&[
        (0x0000_0001, TYPE_INT32, 40, int32_bytes(&features)),
        (
            0x0000_0002,
            TYPE_FLOAT,
            3,
            float_bytes(&[5.59, 2.2, seed as f32 * 0.01]),
        ),
        (0x0000_0003, TYPE_RATIONAL, 2, int32_bytes(&[1, 2, 3, 4])),
    ])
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
