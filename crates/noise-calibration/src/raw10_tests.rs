//! Тесты распаковки RAW10: значения восстанавливаются побитно, мусор в хвосте строки не читается.

use camera_contract::geometry::{PixelRect, PixelSize};
use raw_series::{RecordedRegion, RegionKind};

use super::*;

fn region_with(width: u32, height: u32, stride: u32, bytes: Vec<u8>) -> RecordedRegion {
    RecordedRegion {
        name: "r".to_owned(),
        kind: RegionKind::Crop,
        rect: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        },
        row_stride_bytes: stride,
        rows: height,
        bytes,
    }
}

#[test]
fn every_ten_bit_value_survives_the_packed_layout() {
    // Группа из значений с разными младшими битами: 0, 1, 2, 3 в младших и разные старшие.
    // 1023 = 0b11_1111_1111: старшие 8 бит 255, младшие 3.
    // 513 = 0b10_0000_0001: старшие 128, младшие 1.
    // 2 = 0b00_0000_0010: старшие 0, младшие 2.
    // 700 = 0b10_1011_1100: старшие 175, младшие 0.
    let low_bits = 3 | (1 << 2) | (2 << 4);
    let group = vec![255u8, 128, 0, 175, low_bits];
    let region = region_with(4, 1, 5, group);
    assert_eq!(unpack_region(&region).unwrap(), vec![1023, 513, 2, 700]);
}

#[test]
fn row_padding_is_skipped_and_rows_are_independent() {
    // Две строки по 4 пикселя, шаг 8 байт: после 5 значащих байт идут три байта-мусора 0xFF.
    let mut bytes = vec![10, 20, 30, 40, 0b11_10_01_00];
    bytes.extend([0xFF; 3]);
    bytes.extend([1, 2, 3, 4, 0]);
    bytes.extend([0xFF; 3]);
    let region = region_with(4, 2, 8, bytes);
    let samples = unpack_region(&region).unwrap();
    assert_eq!(samples, vec![40, 81, 122, 163, 4, 8, 12, 16]);
}

#[test]
fn malformed_regions_are_rejected_with_distinct_errors() {
    assert_eq!(
        unpack_region(&region_with(6, 1, 10, vec![0; 10])),
        Err(UnpackError::WidthNotMultipleOfFour { width: 6 })
    );
    assert_eq!(
        unpack_region(&region_with(8, 1, 5, vec![0; 5])),
        Err(UnpackError::StrideTooSmall {
            width: 8,
            row_stride_bytes: 5,
            needed_row_bytes: 10
        })
    );
    assert_eq!(
        unpack_region(&region_with(4, 2, 5, vec![0; 5])),
        Err(UnpackError::TooFewBytes {
            actual: 5,
            expected: 10
        })
    );
}

#[test]
fn last_row_without_stride_padding_is_accepted() {
    // Две строки по 4 пикселя, шаг 8: у последней строки хвоста шага нет (всего 8 + 5 = 13 байт).
    let mut bytes = vec![10, 20, 30, 40, 0];
    bytes.extend([0xFF; 3]);
    bytes.extend([1, 2, 3, 4, 0]);
    let region = region_with(4, 2, 8, bytes);
    assert_eq!(unpack_region(&region).unwrap(), vec![40, 80, 120, 160, 4, 8, 12, 16]);
}
