//! Размещение вырезок «центр» и «угол» внутри полезной области кадра.
//!
//! Правила областей формата серии: x и ширина кратны выравниванию столбцов формата (RAW10 — 4
//! пикселя, потому что 4 пикселя занимают 5 целых байт), y и высота чётны (мозаика 2×2).
//! Вырезка обязана лежать внутри `valid_area` потока: за её границей у основной камеры 16:9
//! буфер заполнен нулями (00 C2), и шум там померить нельзя.

use camera_contract::geometry::{PixelRect, PixelSize};
use raw_series::BufferLayout;

use crate::request::CropPlacement;

/// Высота вырезки и верхней границы кратна двум: цветовая мозаика 2×2.
const ROW_ALIGNMENT: u32 = 2;

/// Почему вырезку разместить нельзя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CropError {
    #[error("полезная область {valid_area:?} выходит за буфер {buffer_width}×{buffer_height}")]
    ValidAreaOutsideBuffer {
        valid_area: PixelRect,
        buffer_width: u32,
        buffer_height: u32,
    },
    #[error("после выравнивания внутри полезной области {valid_area:?} не остаётся места для вырезки {requested:?}")]
    NothingLeftAfterAlignment {
        valid_area: PixelRect,
        requested: PixelSize,
    },
}

fn align_down(value: u32, alignment: u32) -> u32 {
    value - value % alignment
}

fn align_up(value: u32, alignment: u32) -> u32 {
    align_down(value.saturating_add(alignment - 1), alignment)
}

/// Выравненный по осям отрезок `[start, start + length)`.
struct AlignedSpan {
    start: u32,
    length: u32,
}

/// Одна ось: сжимает полезный отрезок до выравненных границ, обрезает заказанный размер вниз до
/// выравнивания и ставит отрезок по заданному месту.
fn place_on_axis(
    valid_start: u32,
    valid_length: u32,
    requested: u32,
    alignment: u32,
    placement: CropPlacement,
) -> Option<AlignedSpan> {
    let first = align_up(valid_start, alignment);
    let end = align_down(valid_start.saturating_add(valid_length), alignment);
    let available = end.checked_sub(first)?;
    let length = align_down(requested.min(available), alignment);
    if length == 0 {
        return None;
    }
    let slack = available - length;
    let offset = match placement {
        CropPlacement::TopLeftCorner => 0,
        CropPlacement::BottomRightCorner => slack,
        // Запас кратен выравниванию, его половина — нет: округляем вниз.
        CropPlacement::Center => align_down(slack / 2, alignment),
    };
    Some(AlignedSpan {
        start: first + offset,
        length,
    })
}

/// Прямоугольник вырезки: внутри `valid_area`, выровнен под правила формата.
pub(crate) fn place_crop(
    valid_area: PixelRect,
    layout: &BufferLayout,
    placement: CropPlacement,
    requested: PixelSize,
) -> Result<PixelRect, CropError> {
    let right = u64::from(valid_area.left) + u64::from(valid_area.size.width);
    let bottom = u64::from(valid_area.top) + u64::from(valid_area.size.height);
    if right > u64::from(layout.width) || bottom > u64::from(layout.height) {
        return Err(CropError::ValidAreaOutsideBuffer {
            valid_area,
            buffer_width: layout.width,
            buffer_height: layout.height,
        });
    }
    let columns = place_on_axis(
        valid_area.left,
        valid_area.size.width,
        requested.width,
        layout.column_alignment(),
        placement,
    );
    let rows = place_on_axis(
        valid_area.top,
        valid_area.size.height,
        requested.height,
        ROW_ALIGNMENT,
        placement,
    );
    match (columns, rows) {
        (Some(columns), Some(rows)) => Ok(PixelRect {
            left: columns.start,
            top: rows.start,
            size: PixelSize::new(columns.length, rows.length),
        }),
        _ => Err(CropError::NothingLeftAfterAlignment { valid_area, requested }),
    }
}

#[cfg(test)]
#[path = "crops_tests.rs"]
mod tests;
