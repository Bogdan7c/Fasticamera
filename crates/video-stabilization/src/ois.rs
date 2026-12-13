//! Адаптация под оптическую стабилизацию объектива (OIS, решение `VD9`).
//!
//! На OnePlus 11 (`CPH2447`) по итогам разведки `00.md`:
//! * `LENS_OPTICAL_STABILIZATION_MODE = OFF` на основной камере реально паркует линзу (`PureGyro`).
//! * Но если `OIS = ON` (например, в темноте от смаза выдержки), линза гасит ~93 % мелкой
//!   дрожи по осям `pitch/yaw`, но не отдаёт свой угол в метаданных (`OIS_SAMPLES = 0`) и не
//!   влияет на крен (`z`). Наивная подача полного сигнала гироскопа в EIS вызвала бы
//!   противофазное двоение картинки.
//!
//! [`OisHybridModel`] решает это двумя путями:
//! 1. При наличии визуального совмещения [`TargetToReference`] из `camera-motion` — берёт
//!    фактическое смещение картинки для `pitch/yaw` (оставляя `z`-крен от гироскопа).
//! 2. Без визуальной подсказки — выделяет гибридным фильтром только крупное/низкочастотное
//!    движение, превышающее ход линзы OIS (~0.65°), подавляя мелкую ВЧ-дрожь, которую линза
//!    уже компенсировала физически.

use camera_motion::{CameraGeometry, TargetToReference};

use crate::config::OisCompensationMode;
use crate::rotation::{UnitQuat, Vec3, mat3_mul, vec_norm};

/// Эффективный ход линзы OIS по pitch/yaw до насыщения (радианы, ~0.65° для IMX890).
const OIS_MAX_STROKE_RAD: f64 = 0.0115;

/// Постоянная времени возврата линзы OIS к центру при плавном ведении, секунды.
const OIS_SPRING_TAU_S: f64 = 0.35;

/// Коэффициент остаточного пропускания ВЧ-дрожи (7 % — по замерам 93 % гашения на CPH2447).
const OIS_HIGH_FREQ_PASSTHROUGH: f64 = 0.07;

/// Снимок смоделированного положения линзы OIS в момент центра кадра.
///
/// Положение выражено углом поворота корпуса, который линза сейчас компенсирует, по осям камеры
/// `(x, y)` (pitch, yaw), в радианах: `0` — линза в центре, `±`[`OIS_MAX_STROKE_RAD`] — на упоре.
///
/// Снимок нужен построчной модели rolling shutter: сколько движения корпуса дойдёт до картинки за время
/// чтения кадра, зависит от того, есть ли у линзы ход в эту сторону. Линза в центре гасит мелкую дрожь
/// (до картинки доходит ~7 %), линза на упоре в сторону движения не гасит ничего (доходит 100 %).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OisLensState {
    offset_rad: [f64; 2],
}

impl OisLensState {
    /// Линза в центре (начальное состояние и состояние после сброса модели).
    pub const CENTERED: Self = Self { offset_rad: [0.0, 0.0] };

    /// Состояние с заданным смещением линзы по `(pitch, yaw)`; значения зажимаются ходом линзы.
    #[must_use]
    pub fn from_offset_rad(offset_rad: [f64; 2]) -> Self {
        Self {
            offset_rad: offset_rad.map(|axis| axis.clamp(-OIS_MAX_STROKE_RAD, OIS_MAX_STROKE_RAD)),
        }
    }

    /// Смещение линзы по `(pitch, yaw)`, радианы.
    #[must_use]
    pub const fn offset_rad(self) -> [f64; 2] {
        self.offset_rad
    }

    /// Поворот **изображения на сенсоре** по `(pitch, yaw)` между центром кадра и моментом, отстоящим от
    /// него на `elapsed_s` секунд (отрицательное — раньше центра), если корпус за это время повернулся на
    /// `body_rotation_xy` радиан.
    ///
    /// `Δθ_изображения = Δθ_корпуса − (L(t) − L_центр)`: линза забирает на себя часть поворота корпуса,
    /// до картинки доходит остаток. `L(t)` считает та же пружинная модель, что ведёт линзу между кадрами
    /// ([`lens_offset_after`]), поэтому построчная поправка и покадровый шаг согласованы.
    #[must_use]
    pub fn image_rotation_xy(self, body_rotation_xy: [f64; 2], elapsed_s: f64) -> [f64; 2] {
        std::array::from_fn(|axis| {
            let offset_at_center = self.offset_rad[axis];
            let offset_at_moment = lens_offset_after(offset_at_center, body_rotation_xy[axis], elapsed_s);
            body_rotation_xy[axis] - (offset_at_moment - offset_at_center)
        })
    }
}

/// Пружинная модель линзы по одной оси: смещение линзы через `elapsed_s` секунд после момента, когда оно
/// равнялось `offset_rad`, если корпус за это время повернулся на `body_rotation_rad`.
///
/// Вперёд по времени (`elapsed_s ≥ 0`): `L' = clamp(L · e^(−Δt/τ) + (1 − p) · Δθ, ±S)` — линза возвращается
/// к центру с постоянной времени `τ` = [`OIS_SPRING_TAU_S`], забирает долю `1 − p` поворота корпуса
/// (`p` = [`OIS_HIGH_FREQ_PASSTHROUGH`]) и упирается в ход `S` = [`OIS_MAX_STROKE_RAD`].
///
/// Назад по времени (`elapsed_s < 0`, строки кадра до его центра) — то же уравнение, решённое
/// относительно более раннего смещения: `L' = clamp((L + (1 − p) · Δθ) · e^(|Δt|/τ), ±S)`.
fn lens_offset_after(offset_rad: f64, body_rotation_rad: f64, elapsed_s: f64) -> f64 {
    let absorbed = (1.0 - OIS_HIGH_FREQ_PASSTHROUGH) * body_rotation_rad;
    let unclamped = if elapsed_s >= 0.0 {
        offset_rad * (-elapsed_s / OIS_SPRING_TAU_S).exp() + absorbed
    } else {
        (offset_rad + absorbed) * (-elapsed_s / OIS_SPRING_TAU_S).exp()
    };
    unclamped.clamp(-OIS_MAX_STROKE_RAD, OIS_MAX_STROKE_RAD)
}

/// Долгая память модели OIS (см. [`crate::StabilizerLongMemory`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OisMemory {
    /// Оценка смещения линзы по `(pitch, yaw)`, радианы.
    pub estimated_lens_offset_rad: [f64; 2],
    /// Момент прошлого кадра, нс: от него считается шаг пружинной модели.
    pub last_time_ns: Option<i64>,
}

/// Модель разделения движения корпуса (гироскоп) и движения картинки (с учётом OIS).
#[derive(Debug, Clone)]
pub struct OisHybridModel {
    /// Оценка текущего смещения линзы OIS в осях камеры по `(x, y)` (pitch, yaw), радианы.
    estimated_lens_offset_rad: [f64; 2],
    last_time_ns: Option<i64>,
}

impl Default for OisHybridModel {
    fn default() -> Self {
        Self::new()
    }
}

impl OisHybridModel {
    /// Создаёт модель с отцентрированной линзой.
    pub fn new() -> Self {
        Self {
            estimated_lens_offset_rad: [0.0, 0.0],
            last_time_ns: None,
        }
    }

    /// Сбрасывает оценку смещения линзы (при смене камеры или рестарте потока).
    pub fn reset(&mut self) {
        self.estimated_lens_offset_rad = [0.0, 0.0];
        self.last_time_ns = None;
    }

    /// Оценивает фактический поворот **изображения на сенсоре** между предыдущим и текущим кадром
    /// в осях камеры, учитывая режим [`OisCompensationMode`] и опциональное совмещение по картинке.
    pub fn effective_camera_step(
        &mut self,
        mode: OisCompensationMode,
        frame_time_ns: i64,
        gyro_delta_cam: UnitQuat,
        geometry: &CameraGeometry,
        image_alignment: Option<&TargetToReference>,
    ) -> UnitQuat {
        let dt_s = self
            .last_time_ns
            .map(|prev| ((frame_time_ns - prev) as f64 / 1e9).clamp(0.0, 0.25))
            .unwrap_or(1.0 / 60.0);
        self.last_time_ns = Some(frame_time_ns);

        match mode {
            OisCompensationMode::PureGyro => {
                self.estimated_lens_offset_rad = [0.0, 0.0];
                gyro_delta_cam
            }
            OisCompensationMode::HybridWithOis => {
                let gyro_vec = gyro_delta_cam.to_rotation_vector();

                // Если от `camera-motion` / GPU-совмещения есть подтверждённый перенос картинки —
                // берём фактический pitch/yaw с сенсора, а крен вокруг оси Z оставляем по гироскопу.
                if let Some(h) = image_alignment
                    && let Some(vis_rot) = extract_rotation_from_homography(geometry, h)
                {
                    let residual_x = gyro_vec[0] - vis_rot[0];
                    let residual_y = gyro_vec[1] - vis_rot[1];
                    self.estimated_lens_offset_rad[0] =
                        (self.estimated_lens_offset_rad[0] + residual_x).clamp(-OIS_MAX_STROKE_RAD, OIS_MAX_STROKE_RAD);
                    self.estimated_lens_offset_rad[1] =
                        (self.estimated_lens_offset_rad[1] + residual_y).clamp(-OIS_MAX_STROKE_RAD, OIS_MAX_STROKE_RAD);
                    return UnitQuat::from_rotation_vector([vis_rot[0], vis_rot[1], gyro_vec[2]]);
                }

                // Без визуальной подсказки: пружинная модель поглощения мелкой ВЧ-дрожи линзой.
                // Сохраняем физику смещения картинки: `Δθ_image = Δθ_body - (L_next - L_prev)`,
                // где `L_prev` затухает к центру по пружине (`L_prev * exp(-dt/τ)`) плюс новая порция
                // гашения ВЧ-движения, зажатая ходом линзы `±OIS_MAX_STROKE_RAD`.
                // Когда корпус останавливается, возврат линзы к центру даёт положительную поправку
                // без накопления постоянного дрейфа.
                let mut effective_xy = [0.0_f64; 2];
                for axis in 0..2 {
                    let prev_offset = self.estimated_lens_offset_rad[axis];
                    let next_offset = lens_offset_after(prev_offset, gyro_vec[axis], dt_s);
                    self.estimated_lens_offset_rad[axis] = next_offset;
                    effective_xy[axis] = gyro_vec[axis] - (next_offset - prev_offset);
                }

                UnitQuat::from_rotation_vector([effective_xy[0], effective_xy[1], gyro_vec[2]])
            }
        }
    }

    /// Текущая оценка смещения линзы OIS по `(pitch, yaw)` в радианах (для диагностики и тестов).
    pub const fn estimated_lens_offset_rad(&self) -> [f64; 2] {
        self.estimated_lens_offset_rad
    }

    /// Снимок долгой памяти модели.
    #[must_use]
    pub const fn memory(&self) -> OisMemory {
        OisMemory {
            estimated_lens_offset_rad: self.estimated_lens_offset_rad,
            last_time_ns: self.last_time_ns,
        }
    }

    /// Возвращает модель к снимку долгой памяти (только для повтора на ПК).
    #[cfg(feature = "replay")]
    pub fn restore_memory(&mut self, memory: OisMemory) {
        self.estimated_lens_offset_rad = memory.estimated_lens_offset_rad;
        self.last_time_ns = memory.last_time_ns;
    }

    /// Снимок положения линзы на момент последнего обработанного кадра — вход построчной модели
    /// rolling shutter ([`crate::warp_grid::RollingShutterLensModel::Stabilized`]).
    pub const fn lens_state(&self) -> OisLensState {
        OisLensState {
            offset_rad: self.estimated_lens_offset_rad,
        }
    }
}

/// Извлекает приближённый вектор поворота `[rx, ry, rz]` из гомографии `K · ΔR · K⁻¹`.
fn extract_rotation_from_homography(geometry: &CameraGeometry, h: &TargetToReference) -> Option<Vec3> {
    if !h.matrix.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let f = geometry.focal_px();
    let pp = geometry.principal_point();
    let k = [[f, 0.0, pp.x], [0.0, f, pp.y], [0.0, 0.0, 1.0]];
    let k_inv = [[1.0 / f, 0.0, -pp.x / f], [0.0, 1.0 / f, -pp.y / f], [0.0, 0.0, 1.0]];
    let r_approx = mat3_mul(&mat3_mul(&k_inv, &h.matrix), &k);

    // Нормируем масштаб по первому столбцу и ортогонализуем по Граму–Шмидту на SO(3).
    let col0_norm = vec_norm([r_approx[0][0], r_approx[1][0], r_approx[2][0]]);
    if col0_norm <= 1e-6 {
        return None;
    }
    let scaled: [[f64; 3]; 3] = std::array::from_fn(|row| std::array::from_fn(|col| r_approx[row][col] / col0_norm));
    let c0 = [scaled[0][0], scaled[1][0], scaled[2][0]];
    let c1 = [scaled[0][1], scaled[1][1], scaled[2][1]];
    let n0 = vec_norm(c0);
    if n0 <= 1e-6 {
        return None;
    }
    let u0 = [c0[0] / n0, c0[1] / n0, c0[2] / n0];
    let proj = u0[0] * c1[0] + u0[1] * c1[1] + u0[2] * c1[2];
    let ortho1 = [c1[0] - proj * u0[0], c1[1] - proj * u0[1], c1[2] - proj * u0[2]];
    let n1 = vec_norm(ortho1);
    if n1 <= 1e-6 {
        return None;
    }
    let u1 = [ortho1[0] / n1, ortho1[1] / n1, ortho1[2] / n1];
    let u2 = [
        u0[1] * u1[2] - u0[2] * u1[1],
        u0[2] * u1[0] - u0[0] * u1[2],
        u0[0] * u1[1] - u0[1] * u1[0],
    ];
    let r = [[u0[0], u1[0], u2[0]], [u0[1], u1[1], u2[1]], [u0[2], u1[2], u2[2]]];
    Some(UnitQuat::from_matrix(&r).to_rotation_vector())
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::ids::LensFacing;
    use camera_motion::{BufferPoint, CameraGeometrySpec, ClockOffset, GyroAxes, OpticalStabilization};

    use super::*;

    fn test_geometry() -> CameraGeometry {
        CameraGeometry::new(CameraGeometrySpec {
            focal_px: 2865.85,
            principal_point: BufferPoint::new(2040.3, 1515.4),
            gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
            stabilization: OpticalStabilization::ActiveUnreported,
            clock_offset: ClockOffset::from_nanos(3_000_000),
        })
        .expect("geom")
    }

    #[test]
    fn hybrid_model_suppresses_small_high_freq_jitter_but_passes_pan_and_roll() {
        let geom = test_geometry();
        let mut model = OisHybridModel::new();

        // Мелкая дрожь ±0.25° по pitch, которую гасит OIS.
        let tiny_jitter = UnitQuat::from_rotation_vector([0.004, -0.003, 0.01]);
        let step_hybrid =
            model.effective_camera_step(OisCompensationMode::HybridWithOis, 16_666_667, tiny_jitter, &geom, None);
        let v = step_hybrid.to_rotation_vector();
        assert!(v[0].abs() < 0.001, "ВЧ-дрожь pitch должна гаситься, получили {}", v[0]);
        assert!(v[1].abs() < 0.001, "ВЧ-дрожь yaw должна гаситься, получили {}", v[1]);
        assert!((v[2] - 0.01).abs() < 1e-6, "крен z проходит на 100 %");

        // Крупная панорама 5° (> хода линзы) должна пройти дальше.
        let big_pan = UnitQuat::from_rotation_vector([0.0, 0.09, 0.0]);
        let step_pan =
            model.effective_camera_step(OisCompensationMode::HybridWithOis, 33_333_333, big_pan, &geom, None);
        assert!(step_pan.to_rotation_vector()[1] > 0.07);
    }

    #[test]
    fn hybrid_uses_visual_alignment_for_pitch_yaw_and_gyro_for_roll() {
        let geom = test_geometry();
        let mut model = OisHybridModel::new();
        let gyro_step = UnitQuat::from_rotation_vector([0.01, -0.02, 0.05]);
        // OIS полностью убрал дрожь по картинке (визуальный сдвиг = 0).
        let step = model.effective_camera_step(
            OisCompensationMode::HybridWithOis,
            16_666_667,
            gyro_step,
            &geom,
            Some(&TargetToReference::IDENTITY),
        );
        let rot = step.to_rotation_vector();
        assert!(rot[0].abs() < 1e-6 && rot[1].abs() < 1e-6);
        assert!((rot[2] - 0.05).abs() < 1e-6);
    }

    #[test]
    fn spring_back_recentering_preserves_zero_net_drift_after_turn_and_stop() {
        let geom = test_geometry();
        let mut model = OisHybridModel::new();
        let dt_ns = 16_666_667_i64;
        let total_turn_rad = 5.0_f64.to_radians();
        let step_turn = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], total_turn_rad / 10.0);

        let mut net_image_yaw = 0.0_f64;
        let mut frame_idx = 1_i64;
        for _ in 0..10 {
            let eff = model.effective_camera_step(
                OisCompensationMode::HybridWithOis,
                frame_idx * dt_ns,
                step_turn,
                &geom,
                None,
            );
            net_image_yaw += eff.to_rotation_vector()[1];
            frame_idx += 1;
        }
        // После остановки корпуса линза за ~2 с возвращается к центру: весь поворот обязан дойти до картинки.
        for _ in 0..150 {
            let eff = model.effective_camera_step(
                OisCompensationMode::HybridWithOis,
                frame_idx * dt_ns,
                UnitQuat::IDENTITY,
                &geom,
                None,
            );
            net_image_yaw += eff.to_rotation_vector()[1];
            frame_idx += 1;
        }
        assert!(
            (net_image_yaw - total_turn_rad).abs() < 0.05_f64.to_radians(),
            "суммарный поворот картинки {}° не должен терять ход линзы OIS (ожидалось 5.00°)",
            net_image_yaw.to_degrees()
        );
        assert!(
            model.estimated_lens_offset_rad()[1].abs() < 0.05_f64.to_radians(),
            "линза должна вернуться в центр после остановки: {}°",
            model.estimated_lens_offset_rad()[1].to_degrees()
        );
    }

    #[test]
    fn spring_step_matches_reference_formula_for_free_and_saturated_lens() {
        // Эталон — исходная покадровая формула модели: L' = clamp(L·e^(−dt/τ) + 0.93·Δθ, ±0.0115),
        // Δθ_image = Δθ − (L' − L). Общая с rolling shutter функция не должна менять покадровый шаг.
        let geom = test_geometry();
        let mut model = OisHybridModel::new();
        let dt_ns = 16_666_667_i64;
        let decay = (-(dt_ns as f64) / 1e9 / 0.35_f64).exp();
        let steps = [0.004, 0.006, 0.009, -0.002, 0.0, -0.02];
        let mut lens = 0.0_f64;
        // Первый вызов модели берёт шаг времени по умолчанию 1/60 с — тот же, что и между кадрами теста.
        for (index, step) in steps.into_iter().enumerate() {
            let next = (lens * decay + 0.93 * step).clamp(-0.0115, 0.0115);
            let expected_image = step - (next - lens);
            lens = next;
            let effective = model.effective_camera_step(
                OisCompensationMode::HybridWithOis,
                (index as i64 + 1) * dt_ns,
                UnitQuat::from_rotation_vector([step, 0.0, 0.0]),
                &geom,
                None,
            );
            let image = effective.to_rotation_vector()[0];
            assert!(
                (image - expected_image).abs() < 1e-7,
                "шаг {index}: картинка {image}, эталон {expected_image}"
            );
            assert!((model.lens_state().offset_rad()[0] - lens).abs() < 1e-7);
        }
    }

    #[test]
    fn lens_state_passes_motion_fully_only_when_the_stroke_is_exhausted() {
        let readout_half_s = 0.007;
        let body = 0.007; // 1 рад/с за половину чтения кадра

        // Линза в центре: до картинки доходит ~7 % поворота корпуса по обеим осям.
        let centered = OisLensState::CENTERED.image_rotation_xy([body, -body], readout_half_s);
        assert!(
            (centered[0] / body - 0.07).abs() < 0.01,
            "центр: {}",
            centered[0] / body
        );
        assert!((centered[1] / -body - 0.07).abs() < 0.01);

        // Линза на упоре +x: дальнейший поворот в ту же сторону линза не гасит — доходит почти всё,
        // а поворот обратно (и по свободной оси y) гасится как обычно.
        let stroke = OisLensState::from_offset_rad([1.0, 0.0]).offset_rad()[0];
        assert!((stroke - 0.0115).abs() < 1e-12, "смещение зажато ходом линзы");
        let saturated = OisLensState::from_offset_rad([stroke, 0.0]);
        let pushed_further = saturated.image_rotation_xy([body, body], readout_half_s);
        assert!(
            pushed_further[0] / body > 0.95,
            "упор: дошло {}",
            pushed_further[0] / body
        );
        assert!(
            (pushed_further[1] / body - 0.07).abs() < 0.01,
            "свободная ось y гасится"
        );
        let pulled_back = saturated.image_rotation_xy([-body, 0.0], readout_half_s);
        // Обратный ход: 7 % поворота корпуса плюс небольшой возврат линзы пружиной к центру.
        assert!(
            pulled_back[0].abs() < 0.15 * body,
            "обратный ход гасится: {}",
            pulled_back[0] / body
        );
    }
}
