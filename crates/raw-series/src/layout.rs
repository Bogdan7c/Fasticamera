//! Раскладка буфера камеры и областей кадра: как кусок буфера ложится в `frames.bin`.
//!
//! # Что здесь владеется
//! * [`BufferLayout`] — описание буфера, как его отдала камера: формат, ширина, высота,
//!   шаг строки (stride) и размер в байтах. Берётся из описания буфера, а не выводится;
//! * [`RegionRequest`] — что просили записать («весь кадр» или прямоугольник);
//! * [`FrameRegion`] — решённая область: прямоугольник, байт на строку и байт на кадр.
//!
//! # Правила областей
//! * «Весь кадр» (`WholeBuffer`) — все байты буфера как есть, со stride и хвостом строки:
//!   читатель отдаёт их приёмнику ISP без пересчёта (`row_stride_bytes` буфера);
//! * вырезка (`Crop`) хранится плотно, без хвоста строки: `stored_row_bytes` = байт на строку
//!   вырезки. Для RAW10 `left` и ширина кратны 4 (4 пикселя = 5 байт), для RAW16 — чётны;
//!   `top` и высота всегда чётны (иначе нарушится мозаика CFA 2×2).

use camera_contract::frame_passport::StreamPassport;
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::raw_format::RawFormat;
use serde::{Deserialize, Serialize};

/// Раскладка RAW-буфера камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferLayout {
    pub format: RawFormat,
    /// Ширина в пикселях.
    pub width: u32,
    /// Высота в пикселях.
    pub height: u32,
    /// Шаг строки в байтах (RAW10: 5120 для 4096 px, 5040 для 4000 px).
    pub row_stride_bytes: u32,
    /// Размер буфера в байтах (по описанию буфера); обязан равняться `row_stride_bytes × height`.
    pub buffer_bytes: u64,
}

/// Что не так с раскладкой или областями.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("размер буфера {width}×{height} нулевой")]
    ZeroSize { width: u32, height: u32 },
    #[error("ширина {width} не подходит формату {format:?}: RAW10 требует кратность 4, RAW16 — чётность")]
    UnalignedWidth { format: RawFormat, width: u32 },
    #[error("шаг строки {row_stride_bytes} Б меньше строки пикселей ({needed_row_bytes} Б)")]
    StrideTooSmall {
        row_stride_bytes: u32,
        needed_row_bytes: u64,
    },
    #[error("размер буфера {buffer_bytes} Б не равен шаг × высота = {expected} Б")]
    BufferBytesMismatch { buffer_bytes: u64, expected: u64 },
    #[error("раскладка {layout_size:?}/{layout_format:?} не совпадает с потоком {stream_size:?}/{stream_format:?}")]
    DisagreesWithStream {
        layout_size: PixelSize,
        layout_format: RawFormat,
        stream_size: PixelSize,
        stream_format: RawFormat,
    },
    #[error("не задано ни одной области кадра")]
    NoRegions,
    #[error("имя области «{name}» повторяется")]
    DuplicateRegionName { name: String },
    #[error("область «{name}»: {problem}")]
    InvalidRegion { name: String, problem: RegionProblem },
}

/// Почему прямоугольник не годится как область.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RegionProblem {
    #[error("пустое имя")]
    EmptyName,
    #[error("прямоугольник пуст")]
    EmptyRect,
    #[error("прямоугольник выходит за буфер")]
    OutsideBuffer,
    #[error("x и ширина для RAW10 должны быть кратны 4, для RAW16 — чётны")]
    UnalignedColumns,
    #[error("y и высота должны быть чётными (мозаика CFA 2×2)")]
    UnalignedRows,
}

impl BufferLayout {
    /// Байт, которые занимает `pixels` подряд идущих пикселей одной строки.
    /// Вызывающий гарантирует кратность (см. [`Self::validate`]).
    pub fn packed_bytes_for_pixels(&self, pixels: u32) -> u64 {
        match self.format {
            RawFormat::Raw10 => u64::from(pixels / 4) * 5,
            RawFormat::Raw16 => u64::from(pixels) * 2,
        }
    }

    /// Минимальная кратность столбцов для формата: RAW10 — 4 пикселя, RAW16 — 2.
    pub const fn column_alignment(&self) -> u32 {
        match self.format {
            RawFormat::Raw10 => 4,
            RawFormat::Raw16 => 2,
        }
    }

    /// Проверяет внутреннюю согласованность раскладки.
    pub fn validate(&self) -> Result<(), LayoutError> {
        if self.width == 0 || self.height == 0 {
            return Err(LayoutError::ZeroSize {
                width: self.width,
                height: self.height,
            });
        }
        if !self.width.is_multiple_of(self.column_alignment()) {
            return Err(LayoutError::UnalignedWidth {
                format: self.format,
                width: self.width,
            });
        }
        let needed_row_bytes = self.packed_bytes_for_pixels(self.width);
        if u64::from(self.row_stride_bytes) < needed_row_bytes {
            return Err(LayoutError::StrideTooSmall {
                row_stride_bytes: self.row_stride_bytes,
                needed_row_bytes,
            });
        }
        let expected = u64::from(self.row_stride_bytes) * u64::from(self.height);
        if self.buffer_bytes != expected {
            return Err(LayoutError::BufferBytesMismatch {
                buffer_bytes: self.buffer_bytes,
                expected,
            });
        }
        Ok(())
    }
}

/// Что просили записать из кадра.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "shape")]
pub enum RegionRequest {
    /// Весь буфер как есть, со stride.
    WholeBuffer { name: String },
    /// Прямоугольник в пикселях буфера.
    Crop { name: String, rect: PixelRect },
}

impl RegionRequest {
    pub fn whole_buffer(name: impl Into<String>) -> Self {
        Self::WholeBuffer { name: name.into() }
    }

    pub fn crop(name: impl Into<String>, rect: PixelRect) -> Self {
        Self::Crop {
            name: name.into(),
            rect,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::WholeBuffer { name } | Self::Crop { name, .. } => name,
        }
    }
}

/// Как область хранится в `frames.bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    /// Все байты буфера, строки со stride буфера.
    WholeBuffer,
    /// Плотно упакованная вырезка, строки без хвоста.
    Crop,
}

/// Решённая область кадра: прямоугольник и точная раскладка её байт в `frames.bin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRegion {
    pub name: String,
    pub kind: RegionKind,
    /// Прямоугольник в пикселях буфера (для «всего кадра» — весь буфер).
    pub rect: PixelRect,
    /// Байт на строку в хранилище (для «всего кадра» — stride буфера, для вырезки — плотно).
    pub stored_row_bytes: u32,
    /// Сколько строк хранится.
    pub stored_rows: u32,
    /// Байт этой области на один кадр (`stored_row_bytes × stored_rows`).
    pub bytes_per_frame: u64,
}

impl FrameRegion {
    /// Решает запрос по раскладке буфера.
    pub fn resolve(request: &RegionRequest, layout: &BufferLayout) -> Result<Self, LayoutError> {
        let invalid = |problem| LayoutError::InvalidRegion {
            name: request.name().to_owned(),
            problem,
        };
        if request.name().is_empty() {
            return Err(invalid(RegionProblem::EmptyName));
        }
        match request {
            RegionRequest::WholeBuffer { name } => Ok(Self {
                name: name.clone(),
                kind: RegionKind::WholeBuffer,
                rect: PixelRect {
                    left: 0,
                    top: 0,
                    size: PixelSize::new(layout.width, layout.height),
                },
                stored_row_bytes: layout.row_stride_bytes,
                stored_rows: layout.height,
                bytes_per_frame: layout.buffer_bytes,
            }),
            RegionRequest::Crop { name, rect } => {
                Self::check_crop(rect, layout).map_err(invalid)?;
                let row_bytes = layout.packed_bytes_for_pixels(rect.size.width);
                // Ширина ≤ ширине буфера, поэтому плотная строка помещается в u32 (строка буфера — u32).
                let stored_row_bytes = u32::try_from(row_bytes).map_err(|_| invalid(RegionProblem::OutsideBuffer))?;
                Ok(Self {
                    name: name.clone(),
                    kind: RegionKind::Crop,
                    rect: *rect,
                    stored_row_bytes,
                    stored_rows: rect.size.height,
                    bytes_per_frame: row_bytes * u64::from(rect.size.height),
                })
            }
        }
    }

    fn check_crop(rect: &PixelRect, layout: &BufferLayout) -> Result<(), RegionProblem> {
        if rect.size.width == 0 || rect.size.height == 0 {
            return Err(RegionProblem::EmptyRect);
        }
        let right = u64::from(rect.left) + u64::from(rect.size.width);
        let bottom = u64::from(rect.top) + u64::from(rect.size.height);
        if right > u64::from(layout.width) || bottom > u64::from(layout.height) {
            return Err(RegionProblem::OutsideBuffer);
        }
        let alignment = layout.column_alignment();
        if !rect.left.is_multiple_of(alignment) || !rect.size.width.is_multiple_of(alignment) {
            return Err(RegionProblem::UnalignedColumns);
        }
        if !rect.top.is_multiple_of(2) || !rect.size.height.is_multiple_of(2) {
            return Err(RegionProblem::UnalignedRows);
        }
        Ok(())
    }

    /// Смещение первого байта области в строке буфера.
    fn source_column_offset_bytes(&self, layout: &BufferLayout) -> u64 {
        layout.packed_bytes_for_pixels(self.rect.left)
    }

    /// Если область — один непрерывный кусок буфера, его диапазон байт (запись без копии).
    pub fn contiguous_source_range(&self, layout: &BufferLayout) -> Option<std::ops::Range<usize>> {
        let stride = u64::from(layout.row_stride_bytes);
        let first_byte = u64::from(self.rect.top) * stride + self.source_column_offset_bytes(layout);
        let whole_rows = self.kind == RegionKind::WholeBuffer
            || (self.rect.left == 0 && u64::from(self.stored_row_bytes) == stride)
            || self.stored_rows == 1;
        if !whole_rows {
            return None;
        }
        let start = usize::try_from(first_byte).ok()?;
        let length = usize::try_from(self.bytes_per_frame).ok()?;
        Some(start..start + length)
    }

    /// Копирует строки вырезки подряд в `output` (для областей, не лежащих одним куском).
    /// `buffer` обязан иметь длину `layout.buffer_bytes` — это проверяет писатель.
    pub fn gather_rows_into(&self, layout: &BufferLayout, buffer: &[u8], output: &mut Vec<u8>) {
        output.clear();
        let stride = layout.row_stride_bytes as usize;
        let column_offset = self.source_column_offset_bytes(layout) as usize;
        let row_bytes = self.stored_row_bytes as usize;
        for row in self.rect.top..self.rect.top + self.stored_rows {
            let start = row as usize * stride + column_offset;
            output.extend_from_slice(&buffer[start..start + row_bytes]);
        }
    }
}

/// Решает все запросы и проверяет раскладку: единая точка входа писателя.
pub fn resolve_regions(layout: &BufferLayout, requests: &[RegionRequest]) -> Result<Vec<FrameRegion>, LayoutError> {
    layout.validate()?;
    if requests.is_empty() {
        return Err(LayoutError::NoRegions);
    }
    let mut regions: Vec<FrameRegion> = Vec::with_capacity(requests.len());
    for request in requests {
        if regions.iter().any(|region| region.name == request.name()) {
            return Err(LayoutError::DuplicateRegionName {
                name: request.name().to_owned(),
            });
        }
        regions.push(FrameRegion::resolve(request, layout)?);
    }
    Ok(regions)
}

/// Раскладка буфера обязана описывать тот же размер и формат, что паспорт потока.
pub(crate) fn check_layout_matches_stream(layout: &BufferLayout, stream: &StreamPassport) -> Result<(), LayoutError> {
    let layout_size = PixelSize::new(layout.width, layout.height);
    if layout_size == stream.buffer_size && layout.format == stream.raw_format {
        return Ok(());
    }
    Err(LayoutError::DisagreesWithStream {
        layout_size,
        layout_format: layout.format,
        stream_size: stream.buffer_size,
        stream_format: stream.raw_format,
    })
}

/// Сколько байт занимает один кадр в `frames.bin`: сумма областей.
pub fn frame_bytes(regions: &[FrameRegion]) -> u64 {
    regions.iter().map(|region| region.bytes_per_frame).sum()
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
