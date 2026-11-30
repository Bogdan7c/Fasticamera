//! Серия, открытая для замера движения: геометрия камеры из профиля, гироскоп и кадры, превращённые
//! в пирамиды яркости (по одной на кадр: пирамида прошлого кадра переиспользуется в следующей паре).
//!
//! Серию читает ТОЛЬКО `raw_series::SeriesReader`; распаковка RAW10 и таблица серий — из
//! `noise-calibration` (дублировать их запрещено).

use std::path::Path;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::PixelRect;
use camera_contract::ids::CameraId;
use camera_motion::image_align::{LumaPyramid, MosaicOrigin, MosaicView};
use camera_motion::{
    BufferPoint, CameraGeometry, DeviceMotionProfile, FrameTiming, ImageAlignConfig, OpticalStabilization,
    PassportTimingFields, ProfileFacing, StreamEpoch, StreamGeometryFacts, StreamKey, TimingError,
};
use noise_calibration::SeriesEntry;
use noise_calibration::raw10::unpack_region;
use raw_series::{GyroPolicy, SeriesReader, WrittenFrame};
use serde::Serialize;
use shell_contract::clock::BoottimeNanos;

use crate::error::MeasureError;
use crate::gyro_track::GyroTrack;
use crate::probes::FrameWindow;

/// Что именно анализируется в кадре.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AnalysedArea {
    /// Вся полезная область кадра: доступны и гироскоп, и сравнение с ним.
    WholeFrame,
    /// Только вырезка (штативные серии с вырезками 512×512): доступна лишь оценка по картинке
    /// (дно оценки); гироскоп не сверяется, потому что геометрия вырезки — не геометрия кадра.
    Crop { region: String },
}

/// Кадр, готовый к совмещению.
pub struct PreparedFrame {
    /// Номер записанного кадра (позиция среди `written`).
    pub index: u64,
    /// Сквозной номер кадра потока: по нему видны пропуски записи.
    pub sequence: u64,
    /// Время строк; без паспорта кадра или с неполным — причина.
    pub timing: Result<FrameTiming, TimingError>,
    pub pyramid: LumaPyramid,
}

/// Неизменные факты серии: всё, что нужно считать пары, не трогая файл.
#[derive(Debug, Clone)]
pub struct SeriesFacts {
    pub entry: SeriesEntry,
    /// Геометрия камеры потока из профиля, вместе с поправкой часов профиля (то, что получил бы продукт).
    pub geometry: CameraGeometry,
    pub facing: ProfileFacing,
    pub area: AnalysedArea,
    pub stream: StreamKey,
    pub gyro: GyroTrack,
    /// Начало анализируемого окна в буфере (левый верхний отсчёт; чётный).
    pub window_origin: MosaicOrigin,
    /// Размер анализируемого окна, пиксели буфера (чётные).
    pub window_width: u32,
    pub window_height: u32,
    /// Сколько показаний гироскопа или кадров ридер отбросил при чтении.
    pub reader_warnings: usize,
}

impl SeriesFacts {
    /// Стабилизация камеры по профилю.
    pub fn stabilization(&self) -> OpticalStabilization {
        self.geometry.stabilization()
    }

    /// Анализируемое окно в пикселях буфера (для точек замера и колец по радиусу).
    pub fn frame_window(&self) -> FrameWindow {
        FrameWindow {
            origin: BufferPoint::new(f64::from(self.window_origin.left), f64::from(self.window_origin.top)),
            width: f64::from(self.window_width),
            height: f64::from(self.window_height),
        }
    }
}

/// Читатель кадров серии: отдаёт кадры готовыми пирамидами.
pub struct FrameReader {
    reader: SeriesReader,
    series_id: String,
    written: Vec<WrittenFrame>,
    /// Сколько строк у кадра для времени строк (высота полезной области).
    valid_rows: u32,
    region_position: usize,
    window: PixelRect,
    window_width: u32,
    window_height: u32,
    static_black: [f32; 4],
}

/// Открывает серию `entry` из `series_root`, сверяет камеру с профилем и читает гироскоп.
pub fn open_series(
    series_root: &Path,
    entry: &SeriesEntry,
    profile: &DeviceMotionProfile,
) -> Result<(SeriesFacts, FrameReader), MeasureError> {
    let series_error = |source| MeasureError::Series {
        series_id: entry.series_id.clone(),
        source,
    };
    let unusable = |reason: String| MeasureError::Unusable {
        series_id: entry.series_id.clone(),
        reason,
    };
    let mut reader = SeriesReader::open(&series_root.join(&entry.series_id)).map_err(series_error)?;
    let manifest = reader.manifest().clone();
    let written = reader.written_frames().to_vec();
    if written.len() < 2 {
        return Err(unusable("в серии меньше двух записанных кадров: пар нет".to_owned()));
    }
    let passport = manifest
        .stream
        .clone()
        .into_passport()
        .map_err(|error| unusable(format!("паспорт потока: {error}")))?;
    let stream_facts = StreamGeometryFacts {
        sensor_orientation: passport.sensor_orientation,
        valid_area: passport.valid_area,
        sensor_area: passport.sensor_area,
    };
    // Нет камеры в профиле — отдельная ошибка (код выхода 4), а не «серия непригодна».
    let geometry =
        profile
            .geometry_for(&entry.camera, &stream_facts)
            .map_err(|source| MeasureError::CameraGeometry {
                series_id: entry.series_id.clone(),
                source,
            })?;
    let profile_entry = profile
        .camera(&entry.camera)
        .ok_or_else(|| MeasureError::CameraGeometry {
            series_id: entry.series_id.clone(),
            source: camera_motion::MotionProfileLookupError::CameraNotInProfile {
                camera: entry.camera.clone(),
            },
        })?;
    let (region_position, area, window) = choose_region(&manifest.regions, passport.valid_area)
        .ok_or_else(|| unusable("в серии нет области, пригодной для замера движения".to_owned()))?;
    if window.left % 2 != 0 || window.top % 2 != 0 {
        return Err(unusable(format!(
            "окно анализа начинается с нечётной позиции ({}, {}): мозаика 2×2 сдвинется",
            window.left, window.top
        )));
    }
    let first = written.first().map_or(0, |frame| frame.sensor_timestamp.as_nanos());
    let last = written.last().map_or(0, |frame| frame.sensor_timestamp.as_nanos());
    let gyro_slice = reader
        .gyro_between(
            BoottimeNanos::from_nanos(first - GYRO_READ_MARGIN_NANOS),
            BoottimeNanos::from_nanos(last + GYRO_READ_MARGIN_NANOS),
            GyroPolicy::default(),
        )
        .map_err(series_error)?;
    let stream = StreamKey {
        camera: CameraId::new(entry.camera.clone()).map_err(|error| unusable(error.to_string()))?,
        epoch: StreamEpoch(0),
    };
    let (window_width, window_height) = (window.size.width & !1, window.size.height & !1);
    let facts = SeriesFacts {
        entry: entry.clone(),
        geometry,
        facing: profile_entry.facing,
        area,
        stream,
        gyro: GyroTrack::new(gyro_slice.samples),
        window_origin: MosaicOrigin {
            left: window.left,
            top: window.top,
        },
        window_width,
        window_height,
        reader_warnings: reader.warnings().len(),
    };
    let frames = FrameReader {
        reader,
        series_id: entry.series_id.clone(),
        written,
        valid_rows: passport.valid_area.size.height,
        region_position,
        window,
        window_width,
        window_height,
        static_black: passport.static_levels.black_level_pattern.map(|level| level as f32),
    };
    Ok((facts, frames))
}

/// Показания гироскопа читаются с запасом вокруг первого и последнего кадра, нс.
const GYRO_READ_MARGIN_NANOS: i64 = 5_000_000_000;

impl FrameReader {
    /// Сколько записанных кадров в серии.
    pub fn frame_count(&self) -> usize {
        self.written.len()
    }

    /// Время первого и последнего записанных кадров (метки сенсора, нс).
    pub fn time_span_nanos(&self) -> (f64, f64) {
        let nanos = |frame: Option<&WrittenFrame>| frame.map_or(0.0, |frame| frame.sensor_timestamp.as_nanos() as f64);
        (nanos(self.written.first()), nanos(self.written.last()))
    }

    /// Читает кадр `position` (позиция среди записанных), распаковывает окно анализа и строит пирамиду под
    /// настройки совмещения `image_config` (уровни и сетка плиток).
    pub fn prepare_frame(
        &mut self,
        position: usize,
        image_config: &ImageAlignConfig,
    ) -> Result<PreparedFrame, MeasureError> {
        let record = self.written[position];
        let frame = self
            .reader
            .read_frame(record.index)
            .map_err(|source| MeasureError::Series {
                series_id: self.series_id.clone(),
                source,
            })?;
        let region = frame
            .regions
            .get(self.region_position)
            .ok_or_else(|| MeasureError::Unusable {
                series_id: self.series_id.clone(),
                reason: format!("в кадре {} нет области №{}", record.index.0, self.region_position),
            })?;
        let samples = unpack_region(region).map_err(|source| {
            MeasureError::Calibration(noise_calibration::CalibrationError::Unpack {
                series_id: self.series_id.clone(),
                region: region.name.clone(),
                source,
            })
        })?;
        let window_samples = window_samples(&samples, region.rect, self.window);
        let view = MosaicView {
            samples: window_samples,
            width: self.window_width,
            height: self.window_height,
            // Окно читается прямо из плоскости области: шаг строки — ширина области, копии нет.
            row_stride: region.rect.size.width,
            black_level: frame_black_level(&record, self.static_black),
            // Начало окна в буфере: пирамида живёт в координатах буфера, как ось камеры и переносы модуля.
            origin: MosaicOrigin {
                left: self.window.left,
                top: self.window.top,
            },
        };
        let pyramid = LumaPyramid::from_mosaic(view, image_config).map_err(|failure| MeasureError::Unusable {
            series_id: self.series_id.clone(),
            reason: format!("пирамида кадра {} не построена: {failure:?}", record.index.0),
        })?;
        Ok(PreparedFrame {
            index: record.index.0,
            sequence: record.sequence.0,
            timing: frame_timing(&record, self.valid_rows),
            pyramid,
        })
    }
}

/// Время строк кадра из паспорта; нет метаданных пары — отдельная причина.
fn frame_timing(record: &WrittenFrame, rows: u32) -> Result<FrameTiming, TimingError> {
    let result = record.capture.details().map(|details| details.result);
    FrameTiming::from_passport(PassportTimingFields {
        exposure_start: SensorTimestamp::from_nanos(record.sensor_timestamp.as_nanos()),
        exposure: result.and_then(|result| result.exposure_time),
        readout_skew: result.and_then(|result| result.rolling_shutter_skew),
        rows,
    })
}

/// Чёрный кадра по правилу продукта (`isp_model::sensor::SensorDescription::frame_levels`): динамический
/// чёрный из результата запроса точнее для этого кадра, без него — статический из характеристик. То же
/// правило у вида «Совмещение» стенда, чтобы замер и стенд строили одну и ту же пирамиду яркости.
fn frame_black_level(record: &WrittenFrame, static_black: [f32; 4]) -> [f32; 4] {
    record
        .capture
        .details()
        .and_then(|details| details.color.dynamic_black_level)
        .unwrap_or(static_black)
}

/// Выбирает область для анализа: ту, что покрывает полезную область кадра целиком (тогда окно —
/// полезная область); иначе вырезку «center» (или первую), окно — вся вырезка.
fn choose_region(
    regions: &[raw_series::FrameRegion],
    valid_area: PixelRect,
) -> Option<(usize, AnalysedArea, PixelRect)> {
    let covers = |outer: PixelRect, inner: PixelRect| {
        outer.left <= inner.left
            && outer.top <= inner.top
            && outer.left + outer.size.width >= inner.left + inner.size.width
            && outer.top + outer.size.height >= inner.top + inner.size.height
    };
    if let Some(position) = regions.iter().position(|region| covers(region.rect, valid_area)) {
        return Some((position, AnalysedArea::WholeFrame, valid_area));
    }
    let position = regions
        .iter()
        .position(|region| region.name == "center")
        .or(if regions.is_empty() { None } else { Some(0) })?;
    let region = &regions[position];
    Some((
        position,
        AnalysedArea::Crop {
            region: region.name.clone(),
        },
        region.rect,
    ))
}

/// Отсчёты плоскости области `region_rect`, начиная с левого верхнего отсчёта окна `window` (оба в
/// пикселях буфера). Строки дальше идут с шагом ширины области: срез читается как мозаика с этим шагом.
/// Окно лежит внутри области (это проверил `choose_region`); если нет — пустой срез, и пирамида честно
/// откажет `FrameTooSmall`, а не прочитает чужие отсчёты.
fn window_samples(region_samples: &[u16], region_rect: PixelRect, window: PixelRect) -> &[u16] {
    let (Some(offset_x), Some(offset_y)) = (
        window.left.checked_sub(region_rect.left),
        window.top.checked_sub(region_rect.top),
    ) else {
        return &[];
    };
    let start = offset_y as usize * region_rect.size.width as usize + offset_x as usize;
    region_samples.get(start..).unwrap_or(&[])
}

#[cfg(test)]
#[path = "series_source_tests.rs"]
mod series_source_tests;
