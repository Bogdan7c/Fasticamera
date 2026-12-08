//! Удержание горизонта (`VD10`):
//! * в `4K` — `Horizon Leveling` (выравнивание крена в пределах вписанного 16:9 внутри `4:3@60`, ±30–45°);
//! * в `1080p` / `720p` — полный `360° Horizon Lock` (произвольный угол вращения 0…360°).
//!
//! Оценка вертикали («вверх» в мире, вектор гравитации противоположного знака) ведётся в
//! **осях устройства** комплементарным слиянием 400 Гц гироскопа (быстрые манёвры, бег) и
//! `TYPE_GRAVITY` / акселерометра (устранение долгосрочного дрейфа без рывков).

use camera_motion::GyroAxes;
use shell_contract::gravity::GravitySample;
use video_contract::HorizonBehavior;

use crate::rotation::{UnitQuat, Vec3, vec_dot, vec_norm, vec_normalize, vec_scale};

/// Номинальное ускорение свободного падения, м/с².
const GRAVITY_NOMINAL_MPS2: f64 = 9.81;

/// Допуск отклонения модуля вектора гравитации от `9.81 м/с²`, при котором поправка от датчика
/// принимается (иначе вероятны ударные линейные ускорения при беге/прыжке).
const GRAVITY_MAGNITUDE_TOLERANCE_MPS2: f64 = 1.8;

/// Постоянная времени комплементарного фильтра гравитации, секунды.
const COMPLEMENTARY_TAU_S: f64 = 0.45;

/// Нижняя и верхняя границы горизонтальной проекции вертикали (sin от угла к оптической оси)
/// для плавного затухания удержания горизонта при съёмке строго вверх/вниз (зенит/надир).
const ZENITH_LOW_SIN: f64 = 0.15;
const ZENITH_HIGH_SIN: f64 = 0.35;

/// Доля предельного геометрического угла в `4K Leveling`, до которой удержание строго 1:1.
const LEVELING_LINEAR_FRACTION: f64 = 0.85;

/// Состояние оценки вектора «вверх» (противоположно ускорению падения, но в Android `TYPE_GRAVITY`
/// вектор направлен вверх — `(0, +9.81, 0)` в вертикальном портрете).
#[derive(Debug, Clone)]
pub struct HorizonTracker {
    /// Единичный вектор «вверх в мире» в текущих осях устройства.
    world_up_in_device: Option<Vec3>,
    last_time_ns: Option<i64>,
    last_gravity_sample_ns: Option<i64>,
}

impl Default for HorizonTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl HorizonTracker {
    /// Создаёт неинициализированный трекер горизонта.
    pub fn new() -> Self {
        Self {
            world_up_in_device: None,
            last_time_ns: None,
            last_gravity_sample_ns: None,
        }
    }

    /// Сбрасывает состояние трекера (при рестарте потока).
    pub fn reset(&mut self) {
        self.world_up_in_device = None;
        self.last_time_ns = None;
        self.last_gravity_sample_ns = None;
    }

    /// Обновляет оценку вертикали к моменту `frame_time_ns`.
    ///
    /// * `delta_device_from_prev` — поворот корпуса `R_dev(prev)⁻¹ · R_dev(curr)` за шаг по гироскопу.
    ///   Так как физический вектор «вверх» в мире неподвижен, в осях тела он поворачивается на
    ///   обратный поворот: `u_dev(curr) = ΔR_devᵀ · u_dev(prev)`.
    /// * `gravity` — последнее известное показание `TYPE_GRAVITY` (может приходить реже ~50 Гц).
    pub fn update(
        &mut self,
        frame_time_ns: i64,
        delta_device_from_prev: UnitQuat,
        gravity: Option<GravitySample>,
    ) -> Option<Vec3> {
        let dt_s = self
            .last_time_ns
            .map(|prev| ((frame_time_ns - prev) as f64 / 1e9).clamp(0.0, 0.25))
            .unwrap_or(0.0);
        self.last_time_ns = Some(frame_time_ns);

        // 1. Предсказание предыдущей вертикали через точный поворот гироскопа за шаг.
        if let Some(prev_up) = self.world_up_in_device {
            let predicted = delta_device_from_prev.inverse().rotate_vec(prev_up);
            self.world_up_in_device = vec_normalize(predicted);
        }

        // 2. Комплементарная коррекция от датчика гравитации (если показание свежее и без удара).
        if let Some(sample) = gravity {
            let g_vec = [
                f64::from(sample.vector.x),
                f64::from(sample.vector.y),
                f64::from(sample.vector.z),
            ];
            let mag = vec_norm(g_vec);
            let age_s = ((frame_time_ns - sample.time.as_nanos()) as f64 / 1e9).abs();
            let valid_mag = (mag - GRAVITY_NOMINAL_MPS2).abs() <= GRAVITY_MAGNITUDE_TOLERANCE_MPS2;
            let is_fresh = age_s <= 0.5;
            let is_new_sample = self
                .last_gravity_sample_ns
                .is_none_or(|prev| sample.time.as_nanos() != prev);

            if valid_mag
                && is_fresh
                && let Some(g_unit) = vec_normalize(g_vec)
            {
                match self.world_up_in_device {
                    None => {
                        self.world_up_in_device = Some(g_unit);
                    }
                    Some(pred_up) if is_new_sample || dt_s > 0.0 => {
                        let step_s = if dt_s > 0.0 { dt_s } else { 1.0 / 60.0 };
                        let alpha = 1.0 - (-step_s / COMPLEMENTARY_TAU_S).exp();
                        // Отклонение > 35° на одном шаге от одиночной помехи гасим мягче.
                        let cos_angle = vec_dot(pred_up, g_unit).clamp(-1.0, 1.0);
                        let effective_alpha = if cos_angle < 0.8 { alpha * 0.25 } else { alpha };
                        let blended = [
                            (1.0 - effective_alpha) * pred_up[0] + effective_alpha * g_unit[0],
                            (1.0 - effective_alpha) * pred_up[1] + effective_alpha * g_unit[1],
                            (1.0 - effective_alpha) * pred_up[2] + effective_alpha * g_unit[2],
                        ];
                        self.world_up_in_device = vec_normalize(blended).or(Some(pred_up));
                    }
                    Some(_) => {}
                }
                self.last_gravity_sample_ns = Some(sample.time.as_nanos());
            }
        }

        self.world_up_in_device
    }

    /// Текущая оценка «вверх» в осях устройства.
    pub fn world_up_in_device(&self) -> Option<Vec3> {
        self.world_up_in_device
    }
}

/// Результат расчёта коррекции горизонта для одного кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonRollDecision {
    /// Измеренный крен камеры относительно горизонта, радианы.
    pub measured_roll_rad: f64,
    /// Применяемая угловая поправка вокруг оптической оси (`z` камеры), радианы.
    pub correction_roll_rad: f64,
    /// Была ли коррекция ослаблена из-за предела `4K Leveling` или зенита.
    pub clamped: bool,
}

/// Вычисляет угол крена кадра и требуемую поправку вокруг оси `z` камеры.
///
/// В осях буфера камеры (`x` вправо, `y` вниз, `z` вперёд) «прямой» вертикали соответствует
/// `u_cam = (0, -1, 0)`. Если камера повёрнута на крен `roll` по часовой стрелке вокруг `+z`,
/// то «вверх» в плоскости кадра равен `(-sin(roll), -cos(roll))`, откуда `roll = atan2(-u_x, -u_y)`.
/// Чтобы вернуть горизонт в горизонталь, требуется поворот `R_corr` вокруг `+z` на `-roll`
/// (с учётом затухания в зените и предела `max_leveling_roll_rad` для `4K Leveling`).
pub fn compute_horizon_roll_decision(
    behavior: HorizonBehavior,
    world_up_in_device: Option<Vec3>,
    axes: &GyroAxes,
    max_leveling_roll_rad: f64,
) -> HorizonRollDecision {
    let (Some(up_dev), false) = (world_up_in_device, matches!(behavior, HorizonBehavior::Disabled)) else {
        return HorizonRollDecision {
            measured_roll_rad: 0.0,
            correction_roll_rad: 0.0,
            clamped: false,
        };
    };

    let up_cam = axes.to_camera(up_dev);
    let horiz_norm = (up_cam[0] * up_cam[0] + up_cam[1] * up_cam[1]).sqrt();
    if horiz_norm <= 1e-6 {
        return HorizonRollDecision {
            measured_roll_rad: 0.0,
            correction_roll_rad: 0.0,
            clamped: true,
        };
    }

    // Вес затухания при съёмке строго вертикально вверх/вниз (сингулярность азимута).
    let zenith_weight = smoothstep(ZENITH_LOW_SIN, ZENITH_HIGH_SIN, horiz_norm);
    let measured_roll_rad = (-up_cam[0]).atan2(-up_cam[1]);

    match behavior {
        HorizonBehavior::Disabled => HorizonRollDecision {
            measured_roll_rad: 0.0,
            correction_roll_rad: 0.0,
            clamped: false,
        },
        HorizonBehavior::Full360Lock => {
            let correction = -measured_roll_rad * zenith_weight;
            HorizonRollDecision {
                measured_roll_rad,
                correction_roll_rad: correction,
                clamped: zenith_weight < 0.999,
            }
        }
        HorizonBehavior::Leveling => {
            let max_roll = max_leveling_roll_rad.max(0.0);
            let limited = soft_saturate_roll(measured_roll_rad, max_roll);
            let clamped = (limited - measured_roll_rad).abs() > 1e-4 || zenith_weight < 0.999;
            HorizonRollDecision {
                measured_roll_rad,
                correction_roll_rad: -limited * zenith_weight,
                clamped,
            }
        }
    }
}

/// Переводит поправку крена в осях камеры в поворот «виртуальный выровненный луч → реальный луч сенсора».
///
/// Если камера завалена на `+φ` (`measured_roll_rad = +φ`), то `correction_roll_rad = -φ`.
/// Для выравнивания мира `R_cam · R_corr = R_z(+φ) · R_z(-φ) = I`, то есть
/// `d_cam = R_z(correction_roll_rad) · d_virt`.
pub fn roll_correction_to_camera_quat(correction_roll_rad: f64) -> UnitQuat {
    UnitQuat::from_axis_angle([0.0, 0.0, 1.0], correction_roll_rad)
}

/// Точная 1:1 линейная характеристика до `0.85 * max_roll`, выше — гладкий `C¹`-упор к `max_roll`.
///
/// Благодаря линейному участку до `0.85 * max_roll` наклон 25° внутри допуска 30–45°
/// выравнивается практически с нулевой остаточной ошибкой, а при перекручивании на 90°
/// крен мягко останавливается на `max_roll` без резкого излома.
fn soft_saturate_roll(roll_rad: f64, max_roll_rad: f64) -> f64 {
    if max_roll_rad <= 1e-6 {
        return 0.0;
    }
    let abs_roll = roll_rad.abs();
    let linear_limit = LEVELING_LINEAR_FRACTION * max_roll_rad;
    if abs_roll <= linear_limit {
        return roll_rad;
    }
    let shoulder = max_roll_rad - linear_limit;
    let excess = abs_roll - linear_limit;
    let compressed = linear_limit + shoulder * (excess / shoulder).tanh();
    roll_rad.signum() * compressed.min(max_roll_rad)
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Усредняет вектор «вверх» с плавным поворотом, полезным при инициализации тестов.
#[allow(dead_code, reason = "вспомогательная функция для диагностики и модульных тестов")]
pub(crate) fn rotate_gravity_sample(sample: GravitySample, delta_device: UnitQuat) -> GravitySample {
    let v = [
        f64::from(sample.vector.x),
        f64::from(sample.vector.y),
        f64::from(sample.vector.z),
    ];
    let rotated = vec_scale(delta_device.inverse().rotate_vec(v), 1.0);
    GravitySample {
        time: sample.time,
        vector: shell_contract::gravity::GravityVector {
            x: rotated[0] as f32,
            y: rotated[1] as f32,
            z: rotated[2] as f32,
        },
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::ids::LensFacing;
    use shell_contract::clock::BoottimeNanos;
    use shell_contract::gravity::GravityVector;

    use super::*;

    fn gravity(t_ns: i64, x: f32, y: f32, z: f32) -> GravitySample {
        GravitySample {
            time: BoottimeNanos::from_nanos(t_ns),
            vector: GravityVector { x, y, z },
        }
    }

    #[test]
    fn landscape_upright_gives_zero_roll_and_360_spin_stays_locked() {
        let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
        // Телефон в ландшафте (верх телефона влево: +y устройства влево, +x вверх) -> вверх в мире = +x устройства!
        let mut tracker = HorizonTracker::new();
        let initial_g = gravity(0, 9.81, 0.0, 0.0);
        let up0 = tracker.update(0, UnitQuat::IDENTITY, Some(initial_g)).expect("init");
        let decision0 = compute_horizon_roll_decision(HorizonBehavior::Full360Lock, Some(up0), &axes, 0.6);
        assert!(decision0.measured_roll_rad.abs() < 1e-6, "ландшафт = 0°: {decision0:?}");

        // Поворачиваем корпус вокруг оси камеры +z (= -z устройства) на 135°.
        let angle = 135.0_f64.to_radians();
        let delta_dev = UnitQuat::from_axis_angle([0.0, 0.0, -1.0], angle);
        let up1 = tracker.update(16_666_667, delta_dev, None).expect("gyro track");
        let decision1 = compute_horizon_roll_decision(HorizonBehavior::Full360Lock, Some(up1), &axes, 0.6);
        assert!(
            (decision1.measured_roll_rad + decision1.correction_roll_rad).abs() < 1e-6,
            "крен должен полностью компенсироваться: {decision1:?}"
        );
        assert!(
            (decision1.measured_roll_rad - angle).abs() < 1e-6,
            "ожидали 135°, получили {}",
            decision1.measured_roll_rad.to_degrees()
        );
        // Проверяем итоговую мировую ориентацию камеры после коррекции: R_cam · R_corr == IDENTITY.
        let r_cam = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], angle);
        let r_world_after = r_cam.then(roll_correction_to_camera_quat(decision1.correction_roll_rad));
        assert!(
            r_world_after.angular_distance(UnitQuat::IDENTITY) < 1e-6,
            "поправка крена должна возвращать в 0°: ошибка {} рад",
            r_world_after.angular_distance(UnitQuat::IDENTITY)
        );
    }

    #[test]
    fn leveling_is_exact_at_25_deg_and_saturates_smoothly_at_90_deg() {
        let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
        let max_roll = 35.0_f64.to_radians();

        let tilt_25 = 25.0_f64.to_radians();
        let up_25 = [tilt_25.cos(), tilt_25.sin(), 0.0];
        let d25 = compute_horizon_roll_decision(HorizonBehavior::Leveling, Some(up_25), &axes, max_roll);
        let residual_25 = (d25.measured_roll_rad + d25.correction_roll_rad).abs().to_degrees();
        assert!(residual_25 < 0.05, "на 25° ошибка {residual_25}° > 0.05°");

        let tilt_90 = 90.0_f64.to_radians();
        let up_90 = [tilt_90.cos(), tilt_90.sin(), 0.0];
        let d90 = compute_horizon_roll_decision(HorizonBehavior::Leveling, Some(up_90), &axes, max_roll);
        assert!(d90.clamped);
        assert!(d90.correction_roll_rad.abs() <= max_roll + 1e-6);
    }

    #[test]
    fn shock_acceleration_is_rejected_by_tracker() {
        let mut tracker = HorizonTracker::new();
        tracker.update(0, UnitQuat::IDENTITY, Some(gravity(0, 9.81, 0.0, 0.0)));
        // Ложный удар 25 м/с² вниз/вбок не должен сбить вертикаль.
        let up = tracker
            .update(
                20_000_000,
                UnitQuat::IDENTITY,
                Some(gravity(20_000_000, 0.0, 25.0, 0.0)),
            )
            .expect("up");
        assert!((up[0] - 1.0).abs() < 1e-6 && up[1].abs() < 1e-6);
    }
}
