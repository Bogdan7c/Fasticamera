use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use camera_motion::{BufferPoint, CameraGeometrySpec, ClockOffset, GyroAxes, OpticalStabilization};

use super::*;

fn wide_geometry() -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: 1651.0,
        principal_point: BufferPoint::new(2000.0, 1500.0),
        gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
        stabilization: OpticalStabilization::Absent,
        clock_offset: ClockOffset::ZERO,
    })
    .unwrap()
}

/// Поворот в осях устройства, затем сдвиг по ЗАДАННОЙ матрице 2×3 (px/рад).
fn observations_through(matrix: [[f64; 3]; 2]) -> Vec<AxesObservation> {
    (0..60)
        .map(|index| {
            let phase = index as f64;
            let rotation = [
                0.004 * (phase * 0.7).sin(),
                0.003 * (phase * 1.3).cos(),
                0.0005 * (phase * 0.2).sin(),
            ];
            let apply = |row: [f64; 3]| row.iter().zip(rotation).map(|(a, b)| a * b).sum::<f64>();
            AxesObservation {
                rotation_device_rad: rotation,
                image_center: Shift {
                    x: apply(matrix[0]),
                    y: apply(matrix[1]),
                },
            }
        })
        .collect()
}

#[test]
fn the_expected_matrix_matches_the_wide_camera_measurement_signs() {
    // Замер 04 на ширике: x ≈ −f·θx, y ≈ +f·θy (оси ориентации 90°, задняя камера).
    let expected = expected_matrix(&wide_geometry());
    assert_eq!(expected[0], [-1651.0, 0.0, 0.0]);
    assert_eq!(expected[1], [0.0, 1651.0, 0.0]);
}

#[test]
fn image_moving_exactly_as_expected_is_consistent_with_focal_one() {
    let geometry = wide_geometry();
    let fit = fit_axes(
        &observations_through(expected_matrix(&geometry)),
        &geometry,
        &MeasureSettings::default(),
    )
    .unwrap();
    assert_eq!(fit.verdict, AxesVerdict::Consistent);
    assert!(
        (fit.focal_ratio - 1.0).abs() < 1e-3 && fit.relative_misfit < 1e-3,
        "{fit:?}"
    );
    assert!((fit.effective_focal_px - 1651.0).abs() < 2.0);
}

#[test]
fn a_ten_percent_longer_real_focal_is_reported_as_focal_off() {
    let geometry = wide_geometry();
    let stretched = expected_matrix(&geometry).map(|row| row.map(|value| value * 1.1));
    let fit = fit_axes(&observations_through(stretched), &geometry, &MeasureSettings::default()).unwrap();
    assert_eq!(fit.verdict, AxesVerdict::FocalOff);
    assert!((fit.focal_ratio - 1.1).abs() < 1e-3, "{fit:?}");
}

#[test]
fn one_flipped_axis_is_an_axes_mismatch_not_a_focal_error() {
    let geometry = wide_geometry();
    let mut flipped = expected_matrix(&geometry);
    flipped[1] = flipped[1].map(|value| -value);
    let fit = fit_axes(&observations_through(flipped), &geometry, &MeasureSettings::default()).unwrap();
    assert_eq!(fit.verdict, AxesVerdict::AxesMismatch, "{fit:?}");
}

#[test]
fn swapped_axes_are_a_mismatch() {
    let geometry = wide_geometry();
    let expected = expected_matrix(&geometry);
    let swapped = [expected[1], expected[0]];
    let fit = fit_axes(&observations_through(swapped), &geometry, &MeasureSettings::default()).unwrap();
    assert_eq!(fit.verdict, AxesVerdict::AxesMismatch, "{fit:?}");
}

#[test]
fn too_few_pairs_and_no_motion_are_reported_with_a_reason() {
    let geometry = wide_geometry();
    let settings = MeasureSettings::default();
    let few = observations_through(expected_matrix(&geometry))[..5].to_vec();
    assert!(
        fit_axes(&few, &geometry, &settings)
            .unwrap_err()
            .reason
            .contains("годных пар 5")
    );
    let still: Vec<AxesObservation> = (0..40)
        .map(|index| AxesObservation {
            rotation_device_rad: [0.001 * f64::from(index % 3), 0.001, 0.0],
            image_center: Shift { x: 0.0, y: 0.0 },
        })
        .collect();
    assert!(
        fit_axes(&still, &geometry, &settings)
            .unwrap_err()
            .reason
            .contains("не двигалась")
    );
}
