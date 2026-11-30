//! Тесты сверки областей кадра с манифестом: расхождение — явная ошибка, а не обрезка.

use camera_contract::geometry::{PixelRect, PixelSize};
use raw_series::{RecordedRegion, RegionKind};

use super::*;

fn rect(left: u32) -> PixelRect {
    PixelRect {
        left,
        top: 0,
        size: PixelSize::new(4, 2),
    }
}

fn manifest_region(name: &str, left: u32) -> RegionFrames {
    RegionFrames {
        name: name.to_owned(),
        geometry: PlaneGeometry::from_rect(rect(left)),
        role: RegionRole::Reference,
        frames: Vec::new(),
    }
}

/// Записанная область 4×2 со значением `value` во всех пикселях (RAW10: 5 байт на строку).
fn recorded(name: &str, left: u32, value_high_byte: u8) -> RecordedRegion {
    RecordedRegion {
        name: name.to_owned(),
        kind: RegionKind::Crop,
        rect: rect(left),
        row_stride_bytes: 5,
        rows: 2,
        bytes: [
            [value_high_byte; 4].as_slice(),
            &[0],
            [value_high_byte; 4].as_slice(),
            &[0],
        ]
        .concat(),
    }
}

fn problem_of(result: Result<(), CalibrationError>) -> RegionMismatch {
    match result {
        Err(CalibrationError::RegionLayoutMismatch { problem, .. }) => problem,
        other => panic!("ожидалось расхождение областей, получено {other:?}"),
    }
}

#[test]
fn matching_regions_are_appended_with_unpacked_samples() {
    let mut regions = vec![manifest_region("a", 0), manifest_region("b", 8)];
    append_frame_regions("s", &mut regions, &[recorded("a", 0, 10), recorded("b", 8, 20)]).unwrap();
    assert_eq!(regions[0].frames, vec![vec![40u16; 8]]);
    assert_eq!(regions[1].frames, vec![vec![80u16; 8]]);
}

#[test]
fn count_name_and_rect_mismatches_are_distinct_errors_and_leave_frames_untouched() {
    let mut regions = vec![manifest_region("a", 0), manifest_region("b", 8)];
    assert_eq!(
        problem_of(append_frame_regions("s", &mut regions, &[recorded("a", 0, 1)])),
        RegionMismatch::Count { expected: 2, found: 1 }
    );
    assert!(matches!(
        problem_of(append_frame_regions(
            "s",
            &mut regions,
            &[recorded("a", 0, 1), recorded("x", 8, 1)]
        )),
        RegionMismatch::Name { index: 1, .. }
    ));
    assert!(matches!(
        problem_of(append_frame_regions(
            "s",
            &mut regions,
            &[recorded("a", 0, 1), recorded("b", 12, 1)]
        )),
        RegionMismatch::Rect { .. }
    ));
}
