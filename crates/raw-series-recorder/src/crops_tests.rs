use camera_contract::raw_format::RawFormat;

use super::*;

fn raw10_layout(width: u32, height: u32) -> BufferLayout {
    BufferLayout {
        format: RawFormat::Raw10,
        width,
        height,
        row_stride_bytes: width / 4 * 5,
        buffer_bytes: u64::from(width / 4 * 5) * u64::from(height),
    }
}

fn area(left: u32, top: u32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        left,
        top,
        size: PixelSize::new(width, height),
    }
}

#[test]
fn center_crop_is_centered_and_aligned() {
    let layout = raw10_layout(4096, 3072);
    let rect = place_crop(
        area(0, 0, 4096, 2304),
        &layout,
        CropPlacement::Center,
        PixelSize::new(512, 512),
    )
    .expect("вырезка помещается");
    assert_eq!(
        rect,
        area(1792, 896, 512, 512),
        "центр области 4096×2304, а не буфера 4096×3072"
    );
}

#[test]
fn corner_crops_touch_valid_area_corners() {
    let layout = raw10_layout(4096, 3072);
    let valid = area(0, 0, 4096, 2304);
    let top_left = place_crop(valid, &layout, CropPlacement::TopLeftCorner, PixelSize::new(512, 512)).expect("угол");
    let bottom_right = place_crop(
        valid,
        &layout,
        CropPlacement::BottomRightCorner,
        PixelSize::new(512, 512),
    )
    .expect("угол");
    assert_eq!(top_left, area(0, 0, 512, 512));
    assert_eq!(
        bottom_right,
        area(3584, 1792, 512, 512),
        "нижний правый угол валидной области, не буфера"
    );
}

#[test]
fn requested_size_is_aligned_down_to_format_rules() {
    let layout = raw10_layout(4096, 3072);
    let rect = place_crop(
        area(0, 0, 4096, 3072),
        &layout,
        CropPlacement::Center,
        PixelSize::new(515, 511),
    )
    .expect("вырезка помещается");
    assert_eq!(
        rect.size,
        PixelSize::new(512, 510),
        "ширина вниз до кратной 4, высота до чётной"
    );
    assert_eq!(rect.left % 4, 0);
    assert_eq!(rect.top % 2, 0);
}

#[test]
fn oversized_request_is_clamped_to_valid_area() {
    let layout = raw10_layout(64, 48);
    let rect = place_crop(
        area(0, 0, 64, 32),
        &layout,
        CropPlacement::Center,
        PixelSize::new(1000, 1000),
    )
    .expect("зажимается областью");
    assert_eq!(rect, area(0, 0, 64, 32));
}

#[test]
fn unaligned_valid_area_shrinks_to_aligned_inside() {
    let layout = raw10_layout(64, 48);
    // Область x=2..62: выровненные границы 4..60; y=1..47: 2..46.
    let rect = place_crop(
        area(2, 1, 60, 46),
        &layout,
        CropPlacement::TopLeftCorner,
        PixelSize::new(1000, 1000),
    )
    .expect("помещается");
    assert_eq!(rect, area(4, 2, 56, 44));
}

#[test]
fn valid_area_outside_buffer_is_rejected() {
    let layout = raw10_layout(64, 48);
    let error = place_crop(area(0, 0, 64, 64), &layout, CropPlacement::Center, PixelSize::new(8, 8))
        .expect_err("область больше буфера");
    assert!(matches!(error, CropError::ValidAreaOutsideBuffer { .. }));
}

#[test]
fn request_smaller_than_alignment_is_rejected() {
    let layout = raw10_layout(64, 48);
    let error = place_crop(area(0, 0, 64, 48), &layout, CropPlacement::Center, PixelSize::new(3, 8))
        .expect_err("ширина 3 не даёт ни одной кратной 4");
    assert!(matches!(error, CropError::NothingLeftAfterAlignment { .. }));
}
