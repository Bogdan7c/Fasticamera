//! Поворот камеры по гироскопу и перенос по нему.
//!
//! # Как считается
//! 1. Моменты кадров: середина экспозиции каждой полосы строк опорного кадра и кадра-цели
//!    (с поправкой часов камеры `CameraGeometry::clock_offset`). Нужный интервал — от самого раннего
//!    до самого позднего; нечисловой интервал — исход `GyroUnavailable::NonFiniteInterval`.
//! 2. Покрытие: показания обязаны покрывать интервал без дыр больше `max_gap`, иначе
//!    [`GyroPrediction::Unavailable`] — «движения нет» модуль никогда не изображает.
//! 3. Поворот полосы — интеграл угловой скорости между временами её строки в двух кадрах
//!    (`timeline`), записанный в осях камеры опорного момента (`R_ref⁻¹ · R_target`).
//! 4. Перенос — гомография `K · ΔR · K⁻¹`: точка цели `p_t` → луч `d_t = K⁻¹·p_t` → в осях
//!    опорного кадра `d_ref = ΔR · d_t` → `p_ref = K · d_ref`.
//!
//! # Проверка знака
//! Камера повернулась вокруг своей оси `y` (вниз) на `+θ`: она стала смотреть вправо (ось `z`
//! ушла к `+x`). Точка, лежащая в цели в центре, в опорном кадре была правее: `x_ref ≈ cx + f·tanθ`.
//! Формула `d_ref = ΔR·d_t` с `d_t = (0, 0, 1)` даёт `(sinθ, 0, cosθ)` — то же самое.
//! Тесты закрепляют это независимой проекцией 3D-точек.
//!
//! # Перекос затвора
//! См. `shutter`: полосы по высоте, средняя гомография плюс линейная по строке поправка сдвига.
//!
//! # Ограничение модели
//! Время опорного кадра берётся для ТОЙ ЖЕ строки, что у цели, хотя точка в опорном лежит на
//! другой строке (на сдвиг по y). Ошибка второго порядка `(f·ω)²·перекос·Δt/строк`; на основной
//! (f≈2866, перекос 13,66 мс, 3072 строки) при панораме 43°/с (0,75 рад/с, 2150 px/с) и
//! интервале 33 мс — ≈ 0,7 px. На ручной дрожи — на порядок меньше.

/// Наибольшее число полос по высоте кадра. Больше не нужно: поправка линейная по строке, а
/// каждая полоса — два интегрирования. Настройки вне 1…предела отвергает `GyroConfig::validate`
/// (через `MotionEstimator` они не пройдут); прямой вызов [`predict`] с непроверенными настройками
/// зажимает число в эти пределы, чтобы `u32::MAX` не стал аллокацией миллиардов полос.
pub const MAX_ROLLING_SHUTTER_BANDS: u32 = 64;

pub(crate) mod rotation;
mod shutter;
mod timeline;

use shell_contract::motion::GyroSample;

use self::rotation::{Matrix3, Quaternion};
use self::shutter::{band_center_rows, band_shift_sample, fit_row_shift_correction};
use self::timeline::GyroTimeline;
use crate::answer::GyroUnavailable;
use crate::config::GyroConfig;
use crate::geometry::CameraGeometry;
use crate::matrix3::multiply;
use crate::timing::FrameTiming;
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

/// Поворот камеры на одной полосе строк кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BandRotation {
    /// Строка середины полосы (в строках буфера).
    pub row: f64,
    /// Вектор поворота «цель → опорный» в осях камеры, радианы.
    pub rotation: [f64; 3],
}

/// Перенос, предсказанный гироскопом.
#[derive(Debug, Clone, PartialEq)]
pub struct GyroMotion {
    /// Для точки цели — где она была в опорном кадре.
    pub transform: TargetToReference,
    /// Поворот между серединами экспозиции средних строк кадров, в осях камеры, радианы.
    pub rotation_at_center: [f64; 3],
    /// Повороты по полосам строк (одна полоса, если перекос затвора не учитывается).
    pub bands: Vec<BandRotation>,
}

/// Исход предсказания по гироскопу.
#[derive(Debug, Clone, PartialEq)]
pub enum GyroPrediction {
    Ready(GyroMotion),
    Unavailable(GyroUnavailable),
}

/// Предсказывает перенос «цель → опорный» по показаниям гироскопа.
///
/// Показания могут быть не по порядку и с дублями времени (см. [`GyroTimeline::new`]); срез
/// не меняется. Число полос — `config.rolling_shutter_bands` (0 считается одной полосой, больше
/// [`MAX_ROLLING_SHUTTER_BANDS`] зажимается). Поправка часов — у камеры (`geometry.clock_offset()`).
pub fn predict(
    geometry: &CameraGeometry,
    config: &GyroConfig,
    reference: &FrameTiming,
    target: &FrameTiming,
    samples: &[GyroSample],
) -> GyroPrediction {
    let band_rows = band_center_rows(
        target.rows(),
        config.rolling_shutter_bands.clamp(1, MAX_ROLLING_SHUTTER_BANDS),
    );
    let center_row = f64::from(target.rows()) / 2.0;
    let clock = geometry.clock_offset();
    let rows_to_pair = |row: f64| {
        (
            reference.row_mid_exposure_nanos(row, clock),
            target.row_mid_exposure_nanos(row, clock),
        )
    };

    // Интервал, который обязан покрыть гироскоп: все используемые моменты обоих кадров.
    let moments: Vec<f64> = band_rows
        .iter()
        .chain(std::iter::once(&center_row))
        .flat_map(|&row| {
            let (reference_time, target_time) = rows_to_pair(row);
            [reference_time, target_time]
        })
        .collect();
    // `f64::min` пропускает NaN, поэтому испорченный момент ловится до свёртки, а не теряется в ней.
    if moments.iter().any(|moment| !moment.is_finite()) {
        return GyroPrediction::Unavailable(GyroUnavailable::NonFiniteInterval);
    }
    let interval_start = moments.iter().copied().fold(f64::INFINITY, f64::min);
    let interval_end = moments.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    let timeline = GyroTimeline::new(samples, geometry.gyro_axes());
    if let Err(unavailable) = timeline.check_coverage(interval_start, interval_end, config.max_gap) {
        return GyroPrediction::Unavailable(unavailable);
    }

    let rotation_between_frames = |row: f64| {
        let (reference_time, target_time) = rows_to_pair(row);
        timeline.rotation_between(reference_time, target_time)
    };
    let center_rotation = rotation_between_frames(center_row);
    let band_rotations: Vec<Quaternion> = band_rows.iter().map(|&row| rotation_between_frames(row)).collect();

    GyroPrediction::Ready(GyroMotion {
        transform: shutter_aware_transform(geometry, center_rotation, &band_rows, &band_rotations),
        rotation_at_center: center_rotation.to_rotation_vector(),
        bands: band_rows
            .iter()
            .zip(&band_rotations)
            .map(|(&row, rotation)| BandRotation {
                row,
                rotation: rotation.to_rotation_vector(),
            })
            .collect(),
    })
}

/// Одна гомография на кадр: поворот средних строк плюс линейная по строке поправка, подогнанная
/// так, чтобы в точках `(cx, y_k)` перенос совпал с гомографиями полос. Одна полоса — без поправки.
fn shutter_aware_transform(
    geometry: &CameraGeometry,
    center_rotation: Quaternion,
    band_rows: &[f64],
    band_rotations: &[Quaternion],
) -> TargetToReference {
    let center = homography(geometry, center_rotation);
    if band_rows.len() < 2 {
        return center;
    }
    let shifts: Vec<_> = band_rows
        .iter()
        .zip(band_rotations)
        .map(|(&row, &rotation)| {
            let point = BufferPoint::new(geometry.principal_point().x, row);
            band_shift_sample(&center, &homography(geometry, rotation), point)
        })
        .collect();
    center.then(&fit_row_shift_correction(&shifts))
}

/// `K · R · K⁻¹` — перенос точек цели в опорный кадр при повороте `R` (модель точечной камеры).
fn homography(geometry: &CameraGeometry, rotation: Quaternion) -> TargetToReference {
    let focal = geometry.focal_px();
    let axis = geometry.principal_point();
    let (cx, cy) = (axis.x, axis.y);
    let intrinsics: Matrix3 = [[focal, 0.0, cx], [0.0, focal, cy], [0.0, 0.0, 1.0]];
    let intrinsics_inverse: Matrix3 = [
        [1.0 / focal, 0.0, -cx / focal],
        [0.0, 1.0 / focal, -cy / focal],
        [0.0, 0.0, 1.0],
    ];
    let matrix = multiply(&multiply(&intrinsics, &rotation.to_matrix()), &intrinsics_inverse);
    TargetToReference { matrix }
}

/// Оценивает смаз оптической оси за выдержку целевого кадра по гироскопу (бэклог 14).
/// Интегрирует угловую скорость на интервале `[середина − выдержка/2, середина + выдержка/2]`
/// средней строки; `None`, если показания гироскопа не покрывают окно выдержки или время нечисловое.
pub fn predict_exposure_blur(
    geometry: &CameraGeometry,
    config: &GyroConfig,
    target: &FrameTiming,
    samples: &[GyroSample],
) -> Option<crate::units::PixelDistance> {
    let center_row = f64::from(target.rows()) / 2.0;
    let mid_time = target.row_mid_exposure_nanos(center_row, geometry.clock_offset());
    let half_exposure = target.exposure().as_nanos() as f64 * 0.5;
    if !mid_time.is_finite() || !half_exposure.is_finite() {
        return None;
    }
    if half_exposure == 0.0 {
        return Some(crate::units::PixelDistance(0.0));
    }
    let start_time = mid_time - half_exposure;
    let end_time = mid_time + half_exposure;
    let timeline = GyroTimeline::new(samples, geometry.gyro_axes());
    timeline.check_coverage(start_time, end_time, config.max_gap).ok()?;
    let rotation = timeline.rotation_between(start_time, end_time);
    let transform = homography(geometry, rotation);
    let axis = geometry.principal_point();
    Some(axis.distance_to(transform.map(axis)))
}

#[cfg(test)]
#[path = "gyro_shutter_tests.rs"]
mod gyro_shutter_tests;
#[cfg(test)]
#[path = "gyro_tests.rs"]
mod gyro_tests;
#[cfg(test)]
#[path = "test_support.rs"]
pub(crate) mod test_support;
