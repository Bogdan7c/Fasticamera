//! Малая арифметика поворотов: кватернион и матрицы 3×3. Внешних crate-ов проект не берёт
//! (владелец не доверяет непроверенным), а нужно совсем немного: собрать поворот из вектора,
//! перемножить повороты, вернуть вектор и матрицу.

pub use crate::matrix3::Matrix3;

/// Вектор из трёх чисел (в осях камеры: x вправо, y вниз, z вперёд).
pub type Vector3 = [f64; 3];

/// Ниже этого угла (в радианах) `sin(a/2)/a` считается рядом Тейлора: прямая формула делит
/// почти ноль на почти ноль и теряет точность. Для 1e-8 ошибка ряда порядка 1e-33 — ноль.
const SMALL_ANGLE_RADIANS: f64 = 1e-8;

/// Единичный кватернион поворота `w + xi + yj + zk`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quaternion {
    w: f64,
    x: f64,
    y: f64,
    z: f64,
}

impl Quaternion {
    /// Нет поворота.
    pub const IDENTITY: Self = Self {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    /// Поворот на `|v|` радиан вокруг оси `v` (правило правой руки: «вектор поворота»).
    pub fn from_rotation_vector(rotation: Vector3) -> Self {
        let angle = norm(rotation);
        let half_angle = angle / 2.0;
        // Множитель при оси: sin(a/2) / a (а не / |ось|, чтобы нулевой вектор не делил на ноль).
        let axis_scale = if angle < SMALL_ANGLE_RADIANS {
            0.5 - angle * angle / 48.0
        } else {
            half_angle.sin() / angle
        };
        Self {
            w: half_angle.cos(),
            x: rotation[0] * axis_scale,
            y: rotation[1] * axis_scale,
            z: rotation[2] * axis_scale,
        }
    }

    /// Сначала `self`, потом `next`, где `next` задан в осях тела ПОСЛЕ `self` (повороты тела
    /// в собственных осях): произведение Гамильтона `self · next`. Порядок важен: повороты вокруг
    /// разных осей не коммутируют.
    pub fn then(self, next: Self) -> Self {
        let product = Self {
            w: self.w * next.w - self.x * next.x - self.y * next.y - self.z * next.z,
            x: self.w * next.x + self.x * next.w + self.y * next.z - self.z * next.y,
            y: self.w * next.y - self.x * next.z + self.y * next.w + self.z * next.x,
            z: self.w * next.z + self.x * next.y - self.y * next.x + self.z * next.w,
        };
        product.normalized()
    }

    /// Обратный поворот (для единичного кватерниона — сопряжённый).
    pub fn inverse(self) -> Self {
        Self {
            w: self.w,
            x: -self.x,
            y: -self.y,
            z: -self.z,
        }
    }

    /// Вектор поворота (ось · угол, угол в `[0, π]`); обратно к [`Self::from_rotation_vector`].
    pub fn to_rotation_vector(self) -> Vector3 {
        // q и −q — один и тот же поворот; берём представителя с w ≥ 0, чтобы угол вышел ≤ π.
        let sign = if self.w < 0.0 { -1.0 } else { 1.0 };
        let axis_part = [sign * self.x, sign * self.y, sign * self.z];
        let axis_norm = norm(axis_part);
        // Угол = 2·atan2(|ось|, w); множитель при axis_part — угол / |ось| (при малом угле → 2).
        let factor = if axis_norm < SMALL_ANGLE_RADIANS {
            2.0
        } else {
            2.0 * axis_norm.atan2(sign * self.w) / axis_norm
        };
        [axis_part[0] * factor, axis_part[1] * factor, axis_part[2] * factor]
    }

    /// Матрица поворота: `v_после = M · v_до`.
    pub fn to_matrix(self) -> Matrix3 {
        let Self { w, x, y, z } = self;
        [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - w * z),
                2.0 * (x * z + w * y),
            ],
            [
                2.0 * (x * y + w * z),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - w * x),
            ],
            [
                2.0 * (x * z - w * y),
                2.0 * (y * z + w * x),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ]
    }

    /// Возвращает длину к единице: ошибки округления в сотнях перемножений не копятся.
    fn normalized(self) -> Self {
        let length = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        Self {
            w: self.w / length,
            x: self.x / length,
            y: self.y / length,
            z: self.z / length,
        }
    }
}

/// Длина вектора.
pub fn norm(vector: Vector3) -> f64 {
    (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt()
}
