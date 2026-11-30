//! Распаковка RAW10 (4 пикселя в 5 байтах) из области серии в плоскость 16-битных отсчётов.
//!
//! Готовой CPU-распаковки в workspace нет (есть только GPU-эталон в `gpu-vulkan`, который этому
//! crate-у запрещён правилом границ, и вне workspace — `tools/isp-lab`), поэтому формат разобран здесь.
//! Раскладка (Android `AIMAGE_FORMAT_RAW10`): байты 0–3 группы — старшие 8 бит пикселей 0–3, байт 4 —
//! младшие 2 бита, пиксель `i` в битах `2i..2i+1`.

use raw_series::RecordedRegion;

use crate::error::UnpackError;

/// Сколько пикселей в одной упакованной группе.
const PIXELS_PER_GROUP: u32 = 4;
/// Сколько байт занимает группа.
const BYTES_PER_GROUP: u32 = 5;

/// Плотные отсчёты (байты последней строки могут идти без хвоста шага) области: `width × height` значений `0..=1023`, строка за строкой.
pub fn unpack_region(region: &RecordedRegion) -> Result<Vec<u16>, UnpackError> {
    let width = region.rect.size.width;
    let height = region.rect.size.height;
    if !width.is_multiple_of(PIXELS_PER_GROUP) {
        return Err(UnpackError::WidthNotMultipleOfFour { width });
    }
    let needed_row_bytes = width / PIXELS_PER_GROUP * BYTES_PER_GROUP;
    if region.row_stride_bytes < needed_row_bytes {
        return Err(UnpackError::StrideTooSmall {
            width,
            row_stride_bytes: region.row_stride_bytes,
            needed_row_bytes,
        });
    }
    if region.rows != height {
        return Err(UnpackError::RowsMismatch {
            rows: region.rows,
            rect_rows: height,
        });
    }
    let stride = region.row_stride_bytes as usize;
    // Последней строке хвост шага не нужен: требуем шаг на все строки, кроме последней, плюс её полезные байты.
    let expected = match height {
        0 => 0,
        rows => stride * (rows as usize - 1) + needed_row_bytes as usize,
    };
    if region.bytes.len() < expected {
        return Err(UnpackError::TooFewBytes {
            actual: region.bytes.len(),
            expected,
        });
    }
    if height == 0 {
        return Ok(Vec::new());
    }
    let mut samples = Vec::with_capacity(width as usize * height as usize);
    for row in 0..height as usize {
        let row_bytes = &region.bytes[row * stride..row * stride + needed_row_bytes as usize];
        for group in row_bytes.chunks_exact(BYTES_PER_GROUP as usize) {
            let low_bits = u16::from(group[4]);
            for (pixel, high_byte) in group[..4].iter().enumerate() {
                samples.push(u16::from(*high_byte) << 2 | (low_bits >> (2 * pixel)) & 0b11);
            }
        }
    }
    Ok(samples)
}

#[cfg(test)]
#[path = "raw10_tests.rs"]
mod tests;
