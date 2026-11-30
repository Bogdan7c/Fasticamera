//! Загрузка серии в память: кадры областей распаковываются в 16-битные отсчёты.
//!
//! Серию читает ТОЛЬКО `raw_series::SeriesReader` (формат v1 — владение crate-а `raw-series`).
//! Кадры области держатся в памяти целиком: замер делает несколько проходов (среднее, поправка мерцания,
//! остатки), а перечитывать с диска полугигабайтные серии каждый раз дороже. Объём ограничен настройкой.

use std::path::Path;

use raw_series::SeriesReader;
use serde::Serialize;

use crate::error::{CalibrationError, RegionMismatch};
use crate::geometry::PlaneGeometry;
use crate::index::SeriesEntry;
use crate::raw10::unpack_region;
use crate::series_facts::SeriesFacts;
use crate::settings::AnalysisSettings;

/// Какое место области занимает в кадре: от этого зависят применимые меры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionRole {
    /// Область не в углу полезной области (центр или весь кадр): опорная для модели шума.
    Reference,
    /// Область в левом верхнем углу полезной области (меньше неё): место сильного виньетирования.
    Corner,
}

/// Кадры одной области серии.
#[derive(Debug, Clone)]
pub struct RegionFrames {
    /// Имя области из манифеста.
    pub name: String,
    /// Где область лежит в буфере.
    pub geometry: PlaneGeometry,
    /// Роль области.
    pub role: RegionRole,
    /// Отсчёты кадров: по кадру на элемент, `width × height` значений строка за строкой.
    pub frames: Vec<Vec<u16>>,
}

/// Серия, загруженная для анализа.
#[derive(Debug)]
pub struct LoadedSeries {
    /// Строка индекса.
    pub entry: SeriesEntry,
    /// Факты серии.
    pub facts: SeriesFacts,
    /// Области серии.
    pub regions: Vec<RegionFrames>,
}

/// Устройство серии по её манифесту (без загрузки кадров).
pub fn series_device(series_root: &Path, entry: &SeriesEntry) -> Result<String, CalibrationError> {
    let reader =
        SeriesReader::open(&series_root.join(&entry.series_id)).map_err(|source| CalibrationError::Series {
            series_id: entry.series_id.clone(),
            source,
        })?;
    Ok(reader.manifest().environment.device.clone())
}

/// Загружает серию `entry` из `series_root/<series_id>`.
pub fn load_series(
    series_root: &Path,
    entry: &SeriesEntry,
    settings: &AnalysisSettings,
) -> Result<LoadedSeries, CalibrationError> {
    let series_error = |source| CalibrationError::Series {
        series_id: entry.series_id.clone(),
        source,
    };
    let mut reader = SeriesReader::open(&series_root.join(&entry.series_id)).map_err(series_error)?;
    let manifest = reader.manifest().clone();
    let written = reader.written_frames().to_vec();
    if written.is_empty() {
        return Err(CalibrationError::Unusable {
            series_id: entry.series_id.clone(),
            reason: "в серии нет записанных кадров".to_owned(),
        });
    }
    let stream =
        std::sync::Arc::new(
            manifest
                .stream
                .clone()
                .into_passport()
                .map_err(|error| CalibrationError::Unusable {
                    series_id: entry.series_id.clone(),
                    reason: format!("паспорт потока: {error}"),
                })?,
        );
    check_memory_budget(entry, &manifest.regions, written.len(), settings)?;
    let facts = SeriesFacts::collect(&manifest, std::sync::Arc::clone(&stream), &written);

    let mut regions: Vec<RegionFrames> = manifest
        .regions
        .iter()
        .map(|region| RegionFrames {
            name: region.name.clone(),
            geometry: PlaneGeometry::from_rect(region.rect),
            role: role_of(region.rect, stream.valid_area),
            frames: Vec::with_capacity(written.len()),
        })
        .collect();
    for frame_record in &written {
        let frame = reader.read_frame(frame_record.index).map_err(series_error)?;
        append_frame_regions(&entry.series_id, &mut regions, &frame.regions)?;
    }
    Ok(LoadedSeries {
        entry: entry.clone(),
        facts,
        regions,
    })
}

/// Добавляет области одного кадра к накопленным, сверяя их с манифестом: число, имя, прямоугольник и число
/// отсчётов. Расхождение — явная ошибка, а не молчаливая обрезка по `zip`.
pub(crate) fn append_frame_regions(
    series_id: &str,
    regions: &mut [RegionFrames],
    recorded_regions: &[raw_series::RecordedRegion],
) -> Result<(), CalibrationError> {
    let mismatch = |problem| CalibrationError::RegionLayoutMismatch {
        series_id: series_id.to_owned(),
        problem,
    };
    if regions.len() != recorded_regions.len() {
        return Err(mismatch(RegionMismatch::Count {
            expected: regions.len(),
            found: recorded_regions.len(),
        }));
    }
    for (index, (region_frames, recorded)) in regions.iter_mut().zip(recorded_regions).enumerate() {
        if region_frames.name != recorded.name {
            return Err(mismatch(RegionMismatch::Name {
                index,
                expected: region_frames.name.clone(),
                found: recorded.name.clone(),
            }));
        }
        if PlaneGeometry::from_rect(recorded.rect) != region_frames.geometry {
            return Err(mismatch(RegionMismatch::Rect {
                name: recorded.name.clone(),
            }));
        }
        let samples = unpack_region(recorded).map_err(|source| CalibrationError::Unpack {
            series_id: series_id.to_owned(),
            region: recorded.name.clone(),
            source,
        })?;
        if samples.len() != region_frames.geometry.sample_count() {
            return Err(mismatch(RegionMismatch::SampleCount {
                name: recorded.name.clone(),
                expected: region_frames.geometry.sample_count(),
                found: samples.len(),
            }));
        }
        region_frames.frames.push(samples);
    }
    Ok(())
}

/// Проверяет, что распакованные кадры не превысят лимит памяти настроек.
fn check_memory_budget(
    entry: &SeriesEntry,
    regions: &[raw_series::FrameRegion],
    frame_count: usize,
    settings: &AnalysisSettings,
) -> Result<(), CalibrationError> {
    let samples_per_frame: u64 = regions
        .iter()
        .map(|region| u64::from(region.rect.size.width) * u64::from(region.rect.size.height))
        .sum();
    let needed_bytes = samples_per_frame * frame_count as u64 * std::mem::size_of::<u16>() as u64;
    if needed_bytes > settings.max_series_memory_bytes {
        return Err(CalibrationError::MemoryLimit {
            series_id: entry.series_id.clone(),
            needed_bytes,
            limit_bytes: settings.max_series_memory_bytes,
        });
    }
    Ok(())
}

/// Угловая область: начинается в левом верхнем углу полезной области и меньше неё.
fn role_of(rect: camera_contract::geometry::PixelRect, valid_area: camera_contract::geometry::PixelRect) -> RegionRole {
    let at_corner = rect.left == valid_area.left && rect.top == valid_area.top;
    let smaller = rect.size.width < valid_area.size.width || rect.size.height < valid_area.size.height;
    if at_corner && smaller {
        RegionRole::Corner
    } else {
        RegionRole::Reference
    }
}

#[cfg(test)]
#[path = "loader_tests.rs"]
mod tests;
