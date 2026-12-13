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

use crate::orientation::UpDirection;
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

/// За сколько секунд удержание горизонта плавно включается, если вертикаль появилась посреди потока.
const HORIZON_ENGAGE_S: f64 = 0.4;

/// Есть ли у кадра опора для удержания горизонта — оценка вертикали по датчику гравитации.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HorizonReference {
    /// Вертикаль известна: трекер принял хотя бы одно показание гравитации и ведёт его гироскопом.
    Gravity,
    /// Вертикали нет (датчик гравитации не дал ни одного пригодного показания): горизонт не удерживается,
    /// крен сглаживается как в режиме `Action`.
    Unavailable,
}

/// Что стало с показанием гравитации, поданным вместе с кадром.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GravityOutcome {
    /// Показание принято и вошло в оценку вертикали.
    Used,
    /// Показание старше `0.5 с` относительно кадра и отвергнуто.
    Stale,
    /// Модуль вектора отличается от `9.81 м/с²` больше допуска (удар, бег): показание отвергнуто.
    BadMagnitude,
    /// Показания не было.
    Absent,
}

/// Итог одного обновления [`HorizonTracker::update_with_outcome`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonUpdate {
    /// Оценка «вверх» в осях устройства после обновления (`None`, пока ни одно показание не принято).
    pub world_up_in_device: Option<Vec3>,
    /// Что стало с показанием гравитации.
    pub gravity: GravityOutcome,
    /// Возраст поданного показания относительно кадра, нс: `время кадра − время показания`, положительный —
    /// показание старше кадра. `None`, если показания не было.
    pub gravity_age_ns: Option<i64>,
}

/// Долгая память трекера вертикали: всё, что он переносит между кадрами (см. [`crate::StabilizerLongMemory`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonTrackerMemory {
    /// Оценка «вверх» в осях устройства (`None`, пока вертикаль не известна).
    pub world_up_in_device: Option<Vec3>,
    /// Момент прошлого обновления, нс: от него считается шаг комплементарного фильтра.
    pub last_time_ns: Option<i64>,
    /// Время последнего принятого показания гравитации, нс: по нему отличается новое показание от повторного.
    pub last_gravity_sample_ns: Option<i64>,
}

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
        self.update_with_outcome(frame_time_ns, delta_device_from_prev, gravity)
            .world_up_in_device
    }

    /// То же, что [`Self::update`], но вместе с вертикалью отдаёт, что стало с показанием гравитации
    /// ([`HorizonUpdate`]): принято или отвергнуто и по какой причине. Причина отбраковки определяется здесь,
    /// в том же месте, где показание принимается или отвергается, — второй проверки ради журнала нет.
    pub fn update_with_outcome(
        &mut self,
        frame_time_ns: i64,
        delta_device_from_prev: UnitQuat,
        gravity: Option<GravitySample>,
    ) -> HorizonUpdate {
        let mut outcome = GravityOutcome::Absent;
        let mut gravity_age_ns = None;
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
            // Возраст со знаком: положительный — показание старше момента кадра.
            gravity_age_ns = Some(frame_time_ns.saturating_sub(sample.time.as_nanos()));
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
                outcome = GravityOutcome::Used;
            } else {
                // Возраст — первичная причина: устаревшее показание отвергается как устаревшее, даже если и
                // модуль у него плох. Вектор, который нечем нормировать, — тоже плохой модуль.
                outcome = if is_fresh {
                    GravityOutcome::BadMagnitude
                } else {
                    GravityOutcome::Stale
                };
            }
        }

        HorizonUpdate {
            world_up_in_device: self.world_up_in_device,
            gravity: outcome,
            gravity_age_ns,
        }
    }

    /// Текущая оценка «вверх» в осях устройства.
    pub fn world_up_in_device(&self) -> Option<Vec3> {
        self.world_up_in_device
    }

    /// Снимок долгой памяти трекера.
    #[must_use]
    pub const fn memory(&self) -> HorizonTrackerMemory {
        HorizonTrackerMemory {
            world_up_in_device: self.world_up_in_device,
            last_time_ns: self.last_time_ns,
            last_gravity_sample_ns: self.last_gravity_sample_ns,
        }
    }

    /// Возвращает трекер в состояние снимка (только для повтора на ПК, см. [`crate::VideoStabilizer::restore_long_memory`]).
    #[cfg(feature = "replay")]
    pub fn restore_memory(&mut self, memory: HorizonTrackerMemory) {
        self.world_up_in_device = memory.world_up_in_device;
        self.last_time_ns = memory.last_time_ns;
        self.last_gravity_sample_ns = memory.last_gravity_sample_ns;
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
/// Оси буфера камеры: `x` вправо, `y` вниз, `z` вперёд (в сцену). «Верх для зрителя» `target_up` задаёт
/// [`UpDirection`]: в альбомной ориентации это `(0, −1)`, в портрете (метатег MP4 `rotation = 90°`) —
/// `(−1, 0)`, во время плавного переезда — промежуточный вектор. Если кадр завален по часовой на `roll`, то
/// вектор мира `up_cam = R_z(-roll) · target_up`, откуда
/// `roll = atan2(t_y·u_x - t_x·u_y, t_x·u_x + t_y·u_y)`.
/// Чтобы вернуть горизонт к `target_up`, требуется поворот `R_corr = R_z(-roll)`
/// (с учётом затухания в зените и предела `max_leveling_roll_rad` для `4K Leveling`).
///
/// Принимает и четверть оборота [`crate::VideoOrientationHint`], и непрерывный [`UpDirection`].
pub fn compute_horizon_roll_decision(
    behavior: HorizonBehavior,
    world_up_in_device: Option<Vec3>,
    axes: &GyroAxes,
    up_direction: impl Into<UpDirection>,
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
    let [tx, ty] = up_direction.into().in_buffer();
    let cos_roll = tx * up_cam[0] + ty * up_cam[1];
    let sin_roll = ty * up_cam[0] - tx * up_cam[1];
    let measured_roll_rad = sin_roll.atan2(cos_roll);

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
            let limited = soft_saturate_roll(fold_roll_beyond_quarter_turn(measured_roll_rad), max_roll);
            let clamped = (limited - measured_roll_rad).abs() > 1e-4 || zenith_weight < 0.999;
            HorizonRollDecision {
                measured_roll_rad,
                correction_roll_rad: -limited * zenith_weight,
                clamped,
            }
        }
    }
}

/// Складывает крен за пределами `±90°` обратно к нулю: `roll → sign(roll) · (180° − |roll|)`.
///
/// В `4K Leveling` поправка за пределом всё равно на упоре. Без складывания при перевороте телефона через
/// `±180°` знак упора менялся бы скачком (`+30° → −30°` за один кадр). Со складыванием поправка непрерывна
/// по всему обороту: растёт до упора, держится на нём до `90°`, остаётся на упоре и плавно сходит к нулю
/// к `180°`.
fn fold_roll_beyond_quarter_turn(roll_rad: f64) -> f64 {
    let quarter_turn = std::f64::consts::FRAC_PI_2;
    if roll_rad.abs() <= quarter_turn {
        roll_rad
    } else {
        roll_rad.signum() * (std::f64::consts::PI - roll_rad.abs())
    }
}

/// Снимок состояния плавного включения горизонта (см. [`crate::StabilizerLongMemory`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizonEngagementMemory {
    /// Ни один кадр ещё не выдан.
    NoFramesYet,
    /// Кадры выдаются без вертикали.
    WithoutReference,
    /// Вертикаль появилась посреди потока в момент `start_ns`: идёт плавное включение.
    Engaging {
        /// Момент кадра, с которого началось включение, нс.
        start_ns: i64,
    },
    /// Горизонт удерживается в полную силу.
    Engaged,
}

/// Плавное включение удержания горизонта, когда вертикаль появилась не с первого кадра.
///
/// Пока вертикали нет, крен сглаживается как в `Action` (кадр не выравнивается). Первое принятое показание
/// гравитации без этого перехода выровняло бы кадр одним скачком на весь накопленный наклон. Вес `0 → 1`
/// нарастает по `smoothstep` за [`HORIZON_ENGAGE_S`] по времени кадров: `0` — крен ведёт траектория,
/// `1` — крен целиком ведёт горизонт.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) enum HorizonEngagement {
    /// Ни один кадр ещё не выдан: если вертикаль есть сразу, включать плавно нечего.
    #[default]
    NoFramesYet,
    /// Кадры выдаются без вертикали: горизонт не удерживается.
    WithoutReference,
    /// Вертикаль появилась посреди потока в момент `start_ns`: идёт плавное включение.
    Engaging {
        /// Момент кадра, с которого началось включение.
        start_ns: i64,
    },
    /// Горизонт удерживается в полную силу.
    Engaged,
}

impl HorizonEngagement {
    /// Снимок долгой памяти плавного включения горизонта.
    pub(crate) const fn memory(self) -> HorizonEngagementMemory {
        match self {
            Self::NoFramesYet => HorizonEngagementMemory::NoFramesYet,
            Self::WithoutReference => HorizonEngagementMemory::WithoutReference,
            Self::Engaging { start_ns } => HorizonEngagementMemory::Engaging { start_ns },
            Self::Engaged => HorizonEngagementMemory::Engaged,
        }
    }

    /// Возвращает состояние включения к снимку (только для повтора на ПК).
    #[cfg(feature = "replay")]
    pub(crate) fn restore_memory(&mut self, memory: HorizonEngagementMemory) {
        *self = match memory {
            HorizonEngagementMemory::NoFramesYet => Self::NoFramesYet,
            HorizonEngagementMemory::WithoutReference => Self::WithoutReference,
            HorizonEngagementMemory::Engaging { start_ns } => Self::Engaging { start_ns },
            HorizonEngagementMemory::Engaged => Self::Engaged,
        };
    }

    /// Сбрасывает состояние (новый поток, переворот камеры).
    pub(crate) fn reset(&mut self) {
        *self = Self::NoFramesYet;
    }

    /// Вес удержания горизонта `0..=1` для кадра с моментом `frame_time_ns`; продвигает состояние.
    pub(crate) fn weight_at(&mut self, frame_time_ns: i64, reference: HorizonReference) -> f64 {
        let (next, weight) = match (*self, reference) {
            (_, HorizonReference::Unavailable) => (Self::WithoutReference, 0.0),
            (Self::NoFramesYet | Self::Engaged, HorizonReference::Gravity) => (Self::Engaged, 1.0),
            (Self::WithoutReference, HorizonReference::Gravity) => (
                Self::Engaging {
                    start_ns: frame_time_ns,
                },
                0.0,
            ),
            (Self::Engaging { start_ns }, HorizonReference::Gravity) => {
                let elapsed_s = frame_time_ns.saturating_sub(start_ns) as f64 / 1e9;
                if elapsed_s >= HORIZON_ENGAGE_S {
                    (Self::Engaged, 1.0)
                } else {
                    (
                        Self::Engaging { start_ns },
                        smoothstep(0.0, HORIZON_ENGAGE_S, elapsed_s),
                    )
                }
            }
        };
        *self = next;
        weight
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
#[path = "horizon_tests.rs"]
mod tests;
