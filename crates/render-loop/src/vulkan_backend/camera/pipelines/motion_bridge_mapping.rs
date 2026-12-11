//! Чистая математика перевода матриц движения между координатами сенсора, плоскости превью
//! `FusedDenoiser` и итогом встроенного GPU-совмещения (`motion-vulkan`), а также разбор штампа кадра.

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use camera_contract::geometry::PixelRect;
use camera_motion::{
    FrameStamp, FrameTiming, MotionAnswer, PassportTimingFields, PixelDistance, StreamEpoch, StreamKey,
    TargetToReference,
};
use denoise_model::{FrameAlignment, PlaneTransform};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::PreviewGridPlan;

pub(super) fn preview_mapping(valid_area: PixelRect, preview_plan: Option<&PreviewGridPlan>) -> (f64, f64, f64, f64) {
    match preview_plan {
        None => (1.0_f64, 1.0_f64, f64::from(valid_area.left), f64::from(valid_area.top)),
        Some(plan) => {
            // Формула «плоскость сетки → сенсор» одна, у плана сетки (её же использует перенос памяти шумодава).
            let (scale_x, scale_y) = plan.sensor_px_per_plane_px();
            (
                scale_x,
                scale_y,
                f64::from(plan.source_crop.left),
                f64::from(plan.source_crop.top),
            )
        }
    }
}

fn preview_matrices(sx: f64, sy: f64, ox: f64, oy: f64) -> (TargetToReference, TargetToReference) {
    let p = TargetToReference {
        matrix: [[sx, 0.0, ox], [0.0, sy, oy], [0.0, 0.0, 1.0]],
    };
    let p_inv = TargetToReference {
        matrix: [[1.0 / sx, 0.0, -ox / sx], [0.0, 1.0 / sy, -oy / sy], [0.0, 0.0, 1.0]],
    };
    (p, p_inv)
}

pub(super) fn conjugate_sensor_to_preview(
    transform: &TargetToReference,
    sx: f64,
    sy: f64,
    ox: f64,
    oy: f64,
) -> TargetToReference {
    let (p, p_inv) = preview_matrices(sx, sy, ox, oy);
    p.then(transform).then(&p_inv)
}

/// Восстанавливает матрицу переноса `frame -> anchor` в координатах буфера сенсора из результата GPU-решателя.
///
/// Учитывает сдвиг `origin_and_patch = 2 * anchor_origin_cells` (в `tile_solve_homography.comp`
/// он вычитается из первых двух строк `frame_to_anchor`) и переводит превью -> сенсор.
pub(super) fn recover_sensor_transform_from_gpu_fit(
    frame_to_anchor_preview: [[f64; 3]; 3],
    anchor_origin_cells: [i32; 2],
    mapping: (f64, f64, f64, f64),
) -> Option<TargetToReference> {
    let shift_x = 2.0 * f64::from(anchor_origin_cells[0]);
    let shift_y = 2.0 * f64::from(anchor_origin_cells[1]);
    let [r0, r1, r2] = frame_to_anchor_preview;
    let h_preview = TargetToReference {
        matrix: [
            [
                r0[0] + shift_x * r2[0],
                r0[1] + shift_x * r2[1],
                r0[2] + shift_x * r2[2],
            ],
            [
                r1[0] + shift_y * r2[0],
                r1[1] + shift_y * r2[1],
                r1[2] + shift_y * r2[2],
            ],
            r2,
        ],
    };
    let (sx, sy, ox, oy) = mapping;
    if !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0 && ox.is_finite() && oy.is_finite()) {
        return None;
    }
    let (p, p_inv) = preview_matrices(sx, sy, ox, oy);
    let h_sensor = p_inv.then(&h_preview).then(&p);
    let scale = h_sensor.matrix[2][2];
    if !(scale.is_finite() && scale.abs() > 1e-12) {
        return None;
    }
    let normalized = h_sensor.matrix.map(|row| row.map(|value| value / scale));
    if !normalized.iter().flatten().all(|value| value.is_finite()) {
        return None;
    }
    Some(TargetToReference { matrix: normalized })
}

/// Переводит [`MotionAnswer`] из координат RAW-буфера сенсора в координаты плоскости превью [`FusedDenoiser`].
///
/// Отображение превью в сенсор: `xb = sx * xp + ox`, `yb = sy * yp + oy`, где для `FullSensor`
/// `(sx, sy) = (1, 1)`, `(ox, oy) = (valid_area.left, valid_area.top)`, а для `ScreenSize`
/// `(sx, sy) = (sensor_px_per_preview_cell.0 / 2, sensor_px_per_preview_cell.1 / 2)` и
/// `(ox, oy) = (source_crop.left, source_crop.top)`.
/// Итоговая матрица: `H_plane = P⁻¹ · H_sensor · P`, а ожидаемая ошибка делится на `min(sx, sy)`.
pub fn transform_sensor_to_preview(
    answer: &MotionAnswer,
    valid_area: PixelRect,
    preview_plan: Option<&PreviewGridPlan>,
) -> FrameAlignment {
    let (sx, sy, ox, oy) = preview_mapping(valid_area, preview_plan);
    let min_scale = sx.min(sy);
    match answer {
        MotionAnswer::Unavailable(reason) => FrameAlignment::Unavailable(reason.clone()),
        MotionAnswer::Ready(motion) => {
            let h_plane = conjugate_sensor_to_preview(&motion.transform, sx, sy, ox, oy);
            FrameAlignment::Aligned {
                transform: PlaneTransform::from_matrix(h_plane.matrix),
                expected_error: PixelDistance(motion.expected_error.pixels() / min_scale),
            }
        }
    }
}

/// Собирает [`FrameStamp`] потока для кадра по паспорту.
pub(super) fn frame_stamp_of(passport: &RawFramePassport, stream_gen: StreamGeneration) -> Option<FrameStamp> {
    let (exposure, readout_skew) = match &passport.capture {
        FrameCaptureMeta::Paired(details) => (details.result.exposure_time, details.result.rolling_shutter_skew),
        FrameCaptureMeta::Missing { .. } => (None, None),
    };
    let timing = FrameTiming::from_passport(PassportTimingFields {
        exposure_start: passport.sensor_timestamp,
        exposure,
        readout_skew,
        rows: passport.stream.valid_area.size.height,
    })
    .ok()?;
    Some(FrameStamp {
        stream: StreamKey {
            camera: passport.stream.camera.clone(),
            epoch: StreamEpoch(stream_gen.0),
        },
        timing,
    })
}
