//! Сюжет подставной камеры: паспорт потока, подсказки цвета и одна готовая картинка RAW для показа.
//!
//! Камера ПК-платформы снимает «неподвижную серую стену»: каждый кадр потока несёт ту же мозаику. Это не фикстура
//! для сравнения пикселей (её делают стенды рендера), а вход, чтобы конвейер приложения шёл от кадра до файла.

use std::sync::Arc;

use camera_contract::capabilities::{LensShading, Rational, RawSupport, SensorLevels, VendorProcessingFlags};
use camera_contract::fixtures::main_wide_camera;
use camera_contract::frame_passport::{CaptureColorHints, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use raw_frame_stream::RawFrameLease;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial};

/// Размер кадра подставной камеры. Мал нарочно: тест проверяет путь кадра, а не скорость GPU.
pub const FRAME_SIZE: PixelSize = PixelSize::new(64, 48);
/// Уровень чёрного датчика в отсчётах RAW (10 бит).
pub const BLACK_LEVEL: u16 = 64;
/// Уровень белого датчика в отсчётах RAW (10 бит).
pub const WHITE_LEVEL: u16 = 1023;
/// Серый в отсчётах: заметно выше чёрного и заметно ниже белого, чтобы кадр не был ни чёрным, ни выбеленным.
const WALL_GRAY_LEVEL: u16 = 400;

/// Калибровка цвета камеры из образца OnePlus 11: без неё ISP не знает матриц и не может собрать цвет.
fn color_calibration() -> Vec<camera_contract::capabilities::ColorCalibrationSet> {
    match main_wide_camera().capabilities.raw {
        RawSupport::Supported(info) => info.color_calibration,
        RawSupport::NotSupported => panic!("в образце основной камеры обязан быть RAW"),
    }
}

/// Паспорт потока для камеры `camera`: то, что настоящий бэкенд отдаёт потоку кадров при открытии сессии.
pub fn stream_passport(camera: CameraId) -> StreamPassport {
    StreamPassport {
        camera,
        raw_format: RawFormat::Raw16,
        buffer_size: FRAME_SIZE,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: FRAME_SIZE,
        },
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(FRAME_SIZE),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [u32::from(BLACK_LEVEL); 4],
            white_level: u32::from(WHITE_LEVEL),
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(30).expect("30 к/с допустимы"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: color_calibration(),
    }
}

/// Паспорт для камеры, которую открыл бэкенд (на случай, если сценарий переключит объектив).
pub fn passport_arc(camera: CameraId) -> Arc<StreamPassport> {
    Arc::new(stream_passport(camera))
}

/// Подсказки цвета кадра: нейтраль и усиления, как их отдаёт HAL при автоматическом балансе белого.
pub fn capture_color_hints() -> CaptureColorHints {
    let rational = |numerator| Rational {
        numerator,
        denominator: 1000,
    };
    CaptureColorHints {
        neutral_color_point: Some([rational(900), rational(1000), rational(200)]),
        color_gains: Some(camera_contract::frame_passport::ColorCorrectionGains([
            0.3, 1.0, 1.0, 7.0,
        ])),
        ..CaptureColorHints::default()
    }
}

/// Отсчёт мозаики BGGR в пикселе (x, y): серая стена, одинаковый уровень по всем каналам.
fn wall_texels() -> Vec<u16> {
    (0..FRAME_SIZE.height)
        .flat_map(|_row| (0..FRAME_SIZE.width).map(|_column| WALL_GRAY_LEVEL))
        .collect()
}

/// Импортёр кадров ПК: любой кадр потока превращается в ОДНУ заранее собранную картинку «серая стена».
///
/// На телефоне кадр — это `AHardwareBuffer` камеры; на ПК буфера нет, поэтому импорт подменяется. Всё остальное
/// (опрос видоискателя, ISP, показ, видеошаги) идёт настоящим путём.
pub struct WallImporter {
    image: SyntheticRaw16,
    imports: u64,
}

impl WallImporter {
    /// Собирает картинку на контексте GPU бэкенда. Ошибка создания картинки — отказ показа с причиной.
    pub fn new(context: &GpuContext) -> Result<Self, CameraImportError> {
        let texels = wall_texels();
        let image = SyntheticRaw16::new(context, FRAME_SIZE.width, FRAME_SIZE.height, &texels)?;
        Ok(Self { image, imports: 0 })
    }
}

impl CameraFrameImporter for WallImporter {
    fn import_frame(
        &mut self,
        _lease: &RawFrameLease,
        _submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        self.imports += 1;
        Ok(self.image.source())
    }

    fn retire_completed(&mut self, _completed: SubmissionSerial) {}

    fn release_all_imports_gpu_idle(&mut self) {}

    fn imports_alive(&self) -> usize {
        1
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        ImportCacheCounters {
            hits: self.imports,
            ..ImportCacheCounters::default()
        }
    }
}
