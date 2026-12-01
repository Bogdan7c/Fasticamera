use camera_motion::{BufferPoint, FrameMotion, GyroUnavailable, ImageCheck, ImageVerdict, MotionProvenance};

use super::*;

fn ready(transform: TargetToReference) -> MotionAnswer {
    MotionAnswer::Ready(FrameMotion {
        transform,
        provenance: MotionProvenance::GyroRefinedByImage,
        expected_error: PixelDistance(0.4),
        image: ImageCheck::NotProvided,
        gyro_disagreement: None,
    })
}

fn aligned_transform(alignment: &FrameAlignment) -> PlaneTransform {
    match alignment {
        FrameAlignment::Aligned { transform, .. } => *transform,
        other => panic!("ждали совмещение, получено {other:?}"),
    }
}

fn close(actual: PlanePoint, expected: PlanePoint) -> bool {
    (actual.x - expected.x).abs() < 1e-9 && (actual.y - expected.y).abs() < 1e-9
}

#[test]
fn scale_in_buffer_becomes_conjugated_in_plane() {
    // Масштаб ×2 вокруг начала БУФЕРА; угол плоскости (3, 5).
    let scale = TargetToReference {
        matrix: [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 1.0]],
    };
    let origin = PlaneOrigin { left: 3, top: 5 };
    let alignment = FrameAlignment::from_motion(ready(scale), origin);
    // Плоскость (1, 1) = буфер (4, 6) → буфер (8, 12) = плоскость (5, 7). Без сопряжения было бы (2, 2).
    let mapped = aligned_transform(&alignment)
        .map(PlanePoint { x: 1.0, y: 1.0 })
        .unwrap();
    assert!(close(mapped, PlanePoint { x: 5.0, y: 7.0 }), "{mapped:?}");
    assert!(
        matches!(alignment, FrameAlignment::Aligned { expected_error, .. } if expected_error == PixelDistance(0.4))
    );
}

#[test]
fn projective_answer_agrees_with_the_motion_module_through_the_origin() {
    let projective = TargetToReference {
        matrix: [[1.01, 0.002, -3.0], [-0.001, 0.99, 2.0], [1e-5, -2e-5, 1.0]],
    };
    let origin = PlaneOrigin { left: 17, top: 9 };
    let transform = aligned_transform(&FrameAlignment::from_motion(ready(projective), origin));
    for (x, y) in [(0.5, 0.5), (1000.25, 37.75), (3999.5, 2999.5)] {
        let buffer = projective.map(BufferPoint::new(x + 17.0, y + 9.0));
        let expected = PlanePoint {
            x: buffer.x - 17.0,
            y: buffer.y - 9.0,
        };
        let mapped = transform.map(PlanePoint { x, y }).unwrap();
        assert!(close(mapped, expected), "{mapped:?} vs {expected:?}");
    }
}

#[test]
fn point_behind_the_homography_horizon_has_no_memory() {
    let horizon = TargetToReference {
        matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-0.01, 0.0, 1.0]],
    };
    let transform = PlaneTransform::from_buffer(&horizon, PlaneOrigin { left: 0, top: 0 });
    // w = 1 − 0,01·x ≤ 0 при x ≥ 100.
    assert_eq!(transform.map(PlanePoint { x: 150.0, y: 0.0 }), None);
    assert!(transform.map(PlanePoint { x: 50.0, y: 0.0 }).is_some());
}

#[test]
fn every_unavailable_answer_stays_unavailable_with_its_reason() {
    let reasons = [
        NoMotionReason::DifferentStream,
        NoMotionReason::TargetNotAfterReference,
        NoMotionReason::TooLarge {
            center_shift: PixelDistance(400.0),
        },
        NoMotionReason::ExcessiveMotionBlur {
            blur_px: PixelDistance(35.0),
        },
        NoMotionReason::NoEvidence {
            gyro: GyroUnavailable::NoSamples,
            image: ImageVerdict::NotProvided,
        },
    ];
    for reason in reasons {
        let alignment = FrameAlignment::resolve(AlignmentUse::MotionModule, PlaneOrigin { left: 1, top: 1 }, || {
            MotionAnswer::Unavailable(reason.clone())
        });
        assert_eq!(alignment, FrameAlignment::Unavailable(reason));
    }
}

#[test]
fn assume_static_is_explicit_and_does_not_ask_the_motion_module() {
    let alignment = FrameAlignment::resolve(AlignmentUse::AssumeStatic, PlaneOrigin { left: 0, top: 0 }, || {
        panic!("при допущении неподвижности модуль движения не спрашивают")
    });
    assert_eq!(alignment, FrameAlignment::AssumedStatic);
}
