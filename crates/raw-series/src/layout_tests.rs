//! Тесты раскладки: реальные размеры буфера OnePlus 11 и правила областей.

use super::*;

fn raw10_layout(width: u32, height: u32, stride: u32) -> BufferLayout {
    BufferLayout {
        format: RawFormat::Raw10,
        width,
        height,
        row_stride_bytes: stride,
        buffer_bytes: u64::from(stride) * u64::from(height),
    }
}

fn rect(left: u32, top: u32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        left,
        top,
        size: PixelSize::new(width, height),
    }
}

#[test]
fn oneplus_buffers_validate_with_the_measured_byte_counts() {
    let main = raw10_layout(4096, 3072, 5120);
    assert_eq!(main.validate(), Ok(()));
    assert_eq!(main.buffer_bytes, 15_728_640);
    let wide = raw10_layout(4000, 3000, 5040);
    assert_eq!(wide.validate(), Ok(()));
    assert_eq!(wide.buffer_bytes, 15_120_000);
}

#[test]
fn inconsistent_layouts_are_typed_errors() {
    let mut layout = raw10_layout(4096, 3072, 5120);
    layout.buffer_bytes -= 1;
    assert!(matches!(
        layout.validate(),
        Err(LayoutError::BufferBytesMismatch { .. })
    ));
    assert!(matches!(
        raw10_layout(4096, 3072, 5000).validate(),
        Err(LayoutError::StrideTooSmall {
            needed_row_bytes: 5120,
            ..
        })
    ));
    assert!(matches!(
        raw10_layout(4098, 8, 5200).validate(),
        Err(LayoutError::UnalignedWidth { .. })
    ));
    assert!(matches!(
        raw10_layout(0, 8, 8).validate(),
        Err(LayoutError::ZeroSize { .. })
    ));
}

#[test]
fn whole_buffer_region_keeps_stride_and_every_byte() {
    let layout = raw10_layout(4096, 3072, 5120);
    let region = FrameRegion::resolve(&RegionRequest::whole_buffer("full"), &layout).unwrap();
    assert_eq!(region.kind, RegionKind::WholeBuffer);
    assert_eq!(region.stored_row_bytes, 5120);
    assert_eq!(region.stored_rows, 3072);
    assert_eq!(region.bytes_per_frame, 15_728_640);
    assert_eq!(region.contiguous_source_range(&layout), Some(0..15_728_640));
}

#[test]
fn raw10_crop_is_packed_without_row_padding() {
    let layout = raw10_layout(4096, 3072, 5120);
    // 1024 px = 256 групп по 4 px = 1280 байт на строку.
    let region = FrameRegion::resolve(&RegionRequest::crop("c", rect(512, 100, 1024, 200)), &layout).unwrap();
    assert_eq!(region.stored_row_bytes, 1280);
    assert_eq!(region.bytes_per_frame, 1280 * 200);
    // Вырезка не от левого края — единым куском не лежит.
    assert_eq!(region.contiguous_source_range(&layout), None);
}

#[test]
fn full_width_crop_is_one_contiguous_slice() {
    let layout = raw10_layout(8, 8, 10);
    let region = FrameRegion::resolve(&RegionRequest::crop("rows", rect(0, 2, 8, 4)), &layout).unwrap();
    // Ширина вырезки равна ширине буфера, строка 10 Б = stride: диапазон строк 2..6 подряд.
    assert_eq!(region.contiguous_source_range(&layout), Some(20..60));
}

#[test]
fn gather_rows_copies_exactly_the_cropped_bytes() {
    let layout = raw10_layout(8, 4, 12); // 8 px = 10 Б, ещё 2 Б хвоста строки.
    let buffer: Vec<u8> = (0..48u8).collect();
    let region = FrameRegion::resolve(&RegionRequest::crop("c", rect(4, 2, 4, 2)), &layout).unwrap();
    let mut output = Vec::new();
    region.gather_rows_into(&layout, &buffer, &mut output);
    // Строки 2 и 3; в строке смещение 5 Б (4 px), длина 5 Б.
    assert_eq!(output, vec![29, 30, 31, 32, 33, 41, 42, 43, 44, 45]);
}

#[test]
fn bad_regions_are_rejected_with_the_reason() {
    let layout = raw10_layout(4096, 3072, 5120);
    let problem = |request: RegionRequest| match FrameRegion::resolve(&request, &layout) {
        Err(LayoutError::InvalidRegion { problem, .. }) => problem,
        other => panic!("ожидалась ошибка области, получено {other:?}"),
    };
    assert_eq!(
        problem(RegionRequest::crop("a", rect(2, 0, 64, 64))),
        RegionProblem::UnalignedColumns
    );
    assert_eq!(
        problem(RegionRequest::crop("b", rect(0, 1, 64, 64))),
        RegionProblem::UnalignedRows
    );
    assert_eq!(
        problem(RegionRequest::crop("c", rect(0, 0, 64, 63))),
        RegionProblem::UnalignedRows
    );
    assert_eq!(
        problem(RegionRequest::crop("d", rect(4090, 0, 64, 64))),
        RegionProblem::OutsideBuffer
    );
    assert_eq!(
        problem(RegionRequest::crop("e", rect(0, 0, 0, 64))),
        RegionProblem::EmptyRect
    );
    assert_eq!(problem(RegionRequest::whole_buffer("")), RegionProblem::EmptyName);
}

#[test]
fn raw16_crop_needs_only_even_columns() {
    let layout = BufferLayout {
        format: RawFormat::Raw16,
        width: 64,
        height: 32,
        row_stride_bytes: 128,
        buffer_bytes: 128 * 32,
    };
    assert_eq!(layout.validate(), Ok(()));
    let region = FrameRegion::resolve(&RegionRequest::crop("c", rect(2, 4, 10, 6)), &layout).unwrap();
    assert_eq!(region.stored_row_bytes, 20);
    assert_eq!(region.bytes_per_frame, 120);
}

#[test]
fn resolve_regions_rejects_duplicates_and_empty_lists() {
    let layout = raw10_layout(64, 64, 80);
    assert_eq!(resolve_regions(&layout, &[]), Err(LayoutError::NoRegions));
    let duplicate = [
        RegionRequest::whole_buffer("x"),
        RegionRequest::crop("x", rect(0, 0, 8, 8)),
    ];
    assert!(matches!(
        resolve_regions(&layout, &duplicate),
        Err(LayoutError::DuplicateRegionName { .. })
    ));
    let both = [
        RegionRequest::whole_buffer("full"),
        RegionRequest::crop("c", rect(0, 0, 8, 8)),
    ];
    let regions = resolve_regions(&layout, &both).unwrap();
    assert_eq!(frame_bytes(&regions), 64 * 80 + 10 * 8);
}
