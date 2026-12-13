//! Чистая арифметика поворотов `SO(3)`: векторы, матрицы 3×3 и единичные кватернионы.
//!
//! Вся математика написана в `f64` без внешних математических крейтов.
//! Соглашение осей и порядка умножения полностью совпадает с `camera-motion::gyro::rotation`:
//! * вектор поворота `v` — правая тройка на угол `|v|` радиан вокруг оси `v / |v|`;
//! * композиция `a.then(b)` — сначала `a`, затем `b` в осях тела после `a` (произведение Гамильтона `a · b`).

/// Трёхмерный вектор в `f64`.
pub type Vec3 = [f64; 3];

/// Матрица поворота 3×3 по строкам (`v_out = M · v_in`).
pub type Mat3 = [[f64; 3]; 3];

/// Порог малого угла для разложения `sin(a/2)/a` в ряд Тейлора, радианы.
const SMALL_ANGLE_RAD: f64 = 1e-8;

/// Допуск на коллинеарность/почти единичное скалярное произведение в `slerp`.
const SLERP_LINEAR_DOT: f64 = 1.0 - 1e-10;

/// Число итераций геодезического среднего Фреше/Кархера на `SO(3)`.
const GEODESIC_MEAN_ITERS: usize = 5;

/// Единичный кватернион поворота `w + x·i + y·j + z·k`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnitQuat {
    w: f64,
    x: f64,
    y: f64,
    z: f64,
}

impl UnitQuat {
    /// Тождественный поворот (угол 0).
    pub const IDENTITY: Self = Self {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    /// Собирает кватернион из вектора поворота (ось × угол в радианах).
    pub fn from_rotation_vector(rot: Vec3) -> Self {
        let angle = vec_norm(rot);
        let half = 0.5 * angle;
        let scale = if angle < SMALL_ANGLE_RAD {
            0.5 - angle * angle / 48.0
        } else {
            half.sin() / angle
        };
        Self {
            w: half.cos(),
            x: rot[0] * scale,
            y: rot[1] * scale,
            z: rot[2] * scale,
        }
        .normalized()
    }

    /// Поворот на `angle_rad` вокруг произвольной ненулевой оси `axis`.
    /// Для нулевой оси возвращает `IDENTITY`.
    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let len = vec_norm(axis);
        if len <= 1e-15 || !angle_rad.is_finite() {
            return Self::IDENTITY;
        }
        let inv = angle_rad / len;
        Self::from_rotation_vector([axis[0] * inv, axis[1] * inv, axis[2] * inv])
    }

    /// Извлекает единичный кватернион из ортонормированной матрицы 3×3 (`det = +1`).
    pub fn from_matrix(m: &Mat3) -> Self {
        let trace = m[0][0] + m[1][1] + m[2][2];
        let raw = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Self {
                w: 0.25 * s,
                x: (m[2][1] - m[1][2]) / s,
                y: (m[0][2] - m[2][0]) / s,
                z: (m[1][0] - m[0][1]) / s,
            }
        } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
            let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
            Self {
                w: (m[2][1] - m[1][2]) / s,
                x: 0.25 * s,
                y: (m[0][1] + m[1][0]) / s,
                z: (m[0][2] + m[2][0]) / s,
            }
        } else if m[1][1] > m[2][2] {
            let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
            Self {
                w: (m[0][2] - m[2][0]) / s,
                x: (m[0][1] + m[1][0]) / s,
                y: 0.25 * s,
                z: (m[1][2] + m[2][1]) / s,
            }
        } else {
            let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
            Self {
                w: (m[1][0] - m[0][1]) / s,
                x: (m[0][2] + m[2][0]) / s,
                y: (m[1][2] + m[2][1]) / s,
                z: 0.25 * s,
            }
        };
        raw.normalized()
    }

    /// Композиция: сначала `self`, затем `next` в собственных осях тела (`self · next`).
    pub fn then(self, next: Self) -> Self {
        Self {
            w: self.w * next.w - self.x * next.x - self.y * next.y - self.z * next.z,
            x: self.w * next.x + self.x * next.w + self.y * next.z - self.z * next.y,
            y: self.w * next.y - self.x * next.z + self.y * next.w + self.z * next.x,
            z: self.w * next.z + self.x * next.y - self.y * next.x + self.z * next.w,
        }
        .normalized()
    }

    /// Обратный поворот (сопряжение для единичного кватерниона).
    pub fn inverse(self) -> Self {
        Self {
            w: self.w,
            x: -self.x,
            y: -self.y,
            z: -self.z,
        }
    }

    /// Возвращает вектор поворота (ось × угол в `[0, π]`) с каноническим знаком `w ≥ 0`.
    pub fn to_rotation_vector(self) -> Vec3 {
        let sign = if self.w < 0.0 { -1.0 } else { 1.0 };
        let axis = [sign * self.x, sign * self.y, sign * self.z];
        let axis_norm = vec_norm(axis);
        let factor = if axis_norm < SMALL_ANGLE_RAD {
            2.0
        } else {
            2.0 * axis_norm.atan2(sign * self.w) / axis_norm
        };
        [axis[0] * factor, axis[1] * factor, axis[2] * factor]
    }

    /// Матрица поворота 3×3: `v_out = M · v_in`.
    pub fn to_matrix(self) -> Mat3 {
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

    /// Поворачивает вектор `v` (`M · v`) без сборки промежуточной матрицы.
    pub fn rotate_vec(self, v: Vec3) -> Vec3 {
        let qv = [self.x, self.y, self.z];
        let t = vec_scale(vec_cross(qv, v), 2.0);
        let c = vec_cross(qv, t);
        [
            v[0] + self.w * t[0] + c[0],
            v[1] + self.w * t[1] + c[1],
            v[2] + self.w * t[2] + c[2],
        ]
    }

    /// Сферическая линейная интерполяция по кратчайшей дуге (`t ∈ [0, 1]`).
    pub fn slerp(self, other: Self, t: f64) -> Self {
        let mut dot = self.w * other.w + self.x * other.x + self.y * other.y + self.z * other.z;
        let mut target = other;
        // Гарантируем кратчайшую дугу на S³ (q и -q задают один поворот).
        if dot < 0.0 {
            dot = -dot;
            target = Self {
                w: -other.w,
                x: -other.x,
                y: -other.y,
                z: -other.z,
            };
        }
        let clamped_t = t.clamp(0.0, 1.0);
        if dot > SLERP_LINEAR_DOT {
            return Self {
                w: self.w + clamped_t * (target.w - self.w),
                x: self.x + clamped_t * (target.x - self.x),
                y: self.y + clamped_t * (target.y - self.y),
                z: self.z + clamped_t * (target.z - self.z),
            }
            .normalized();
        }
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin_theta = theta.sin();
        let w0 = ((1.0 - clamped_t) * theta).sin() / sin_theta;
        let w1 = (clamped_t * theta).sin() / sin_theta;
        Self {
            w: w0 * self.w + w1 * target.w,
            x: w0 * self.x + w1 * target.x,
            y: w0 * self.y + w1 * target.y,
            z: w0 * self.z + w1 * target.z,
        }
        .normalized()
    }

    /// Геодезический угол между двумя поворотами в радианах (`[0, π]`).
    pub fn angular_distance(self, other: Self) -> f64 {
        let dot = (self.w * other.w + self.x * other.x + self.y * other.y + self.z * other.z)
            .abs()
            .min(1.0);
        2.0 * dot.acos()
    }

    /// Взвешенное геодезическое среднее (среднее Кархера/Фреше) на `SO(3)` с **неотрицательными** весами.
    ///
    /// Выпуклость ядра на римановом многообразии гарантирует, что сглаженная поза лежит в
    /// геодезической выпуклой оболочке входного окна и **не даёт фазового перехлёста** при остановке.
    pub fn geodesic_mean<I>(items: I) -> Self
    where
        I: IntoIterator<Item = (Self, f64)> + Clone,
    {
        let mut total_w = 0.0;
        let mut lin = [0.0_f64; 4];
        let mut anchor: Option<Self> = None;
        for (q, w) in items.clone() {
            if !w.is_finite() || w <= 0.0 {
                continue;
            }
            let base = *anchor.get_or_insert(q);
            let dot = base.w * q.w + base.x * q.x + base.y * q.y + base.z * q.z;
            let s = if dot < 0.0 { -w } else { w };
            lin[0] += s * q.w;
            lin[1] += s * q.x;
            lin[2] += s * q.y;
            lin[3] += s * q.z;
            total_w += w;
        }
        if total_w <= 0.0 {
            return Self::IDENTITY;
        }
        let mut mean = Self {
            w: lin[0],
            x: lin[1],
            y: lin[2],
            z: lin[3],
        }
        .normalized();

        // Уточнение в касательном пространстве `so(3)` для точного учёта кривизны при больших углах.
        for _ in 0..GEODESIC_MEAN_ITERS {
            let mut delta_sum = [0.0_f64; 3];
            let inv_mean = mean.inverse();
            for (q, w) in items.clone() {
                if !w.is_finite() || w <= 0.0 {
                    continue;
                }
                let tangent = inv_mean.then(q).to_rotation_vector();
                delta_sum[0] += w * tangent[0];
                delta_sum[1] += w * tangent[1];
                delta_sum[2] += w * tangent[2];
            }
            let step = [delta_sum[0] / total_w, delta_sum[1] / total_w, delta_sum[2] / total_w];
            let step_norm = vec_norm(step);
            mean = mean.then(Self::from_rotation_vector(step));
            if step_norm < 1e-11 {
                break;
            }
        }
        mean
    }

    /// Раскладывает поворот на «наклон оси» и «кручение вокруг оси `z`»: `q = swing · twist`.
    ///
    /// * `twist` — поворот вокруг оси `z` на возвращаемый угол (радианы, `(−π, π]`), применяется первым;
    /// * `swing` — кратчайший поворот, переводящий ось `z` в её итоговое направление (его вектор поворота
    ///   лежит в плоскости `xy`).
    ///
    /// В осях камеры `z` — оптическая ось, поэтому `twist` — это крен кадра, а `swing` — сдвиг картинки
    /// по `pitch/yaw`. Формула: `twist = normalize(w, 0, 0, z)`, угол `= 2·atan2(z, w)`,
    /// `swing = q · twist⁻¹`. При наклоне оси ровно на `180°` (`w = z = 0`) кручение не определено и
    /// принимается нулевым.
    pub fn swing_twist_z(self) -> (Self, f64) {
        let sign = if self.w < 0.0 { -1.0 } else { 1.0 };
        let (w, z) = (sign * self.w, sign * self.z);
        if w.hypot(z) <= 1e-12 {
            return (self, 0.0);
        }
        let twist_rad = 2.0 * z.atan2(w);
        let twist = Self::from_axis_angle([0.0, 0.0, 1.0], twist_rad);
        (self.then(twist.inverse()), twist_rad)
    }

    /// Компоненты `(w, x, y, z)` для отладки, тестов и снимков долгой памяти.
    pub const fn components(self) -> [f64; 4] {
        [self.w, self.x, self.y, self.z]
    }

    /// Кватернион из компонент `(w, x, y, z)`, снятых ранее [`Self::components`] (только для повтора на ПК).
    ///
    /// Компоненты берутся как есть, без повторной нормировки: пересчёт длины сменил бы последние биты
    /// у кватерниона, который и так единичный, а повтор обязан вернуть ту же позу бит в бит. Единичность
    /// компонент проверяет вызывающий ([`crate::StabilizerLongMemory::from_words`]).
    #[cfg(feature = "replay")]
    pub(crate) const fn from_wxyz(components: [f64; 4]) -> Self {
        Self {
            w: components[0],
            x: components[1],
            y: components[2],
            z: components[3],
        }
    }

    fn normalized(self) -> Self {
        let len = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if !len.is_finite() || len <= 1e-15 {
            return Self::IDENTITY;
        }
        Self {
            w: self.w / len,
            x: self.x / len,
            y: self.y / len,
            z: self.z / len,
        }
    }
}

/// Норма вектора `|v|`.
pub fn vec_norm(v: Vec3) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Скалярное произведение двух векторов.
pub fn vec_dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Векторное произведение `a × b`.
pub fn vec_cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Масштабирует вектор на скаляр.
pub fn vec_scale(v: Vec3, s: f64) -> Vec3 {
    [v[0] * s, v[1] * s, v[2] * s]
}

/// Нормализует ненулевой вектор; для нулевого или нечислового возвращает `None`.
pub fn vec_normalize(v: Vec3) -> Option<Vec3> {
    if !v.iter().all(|c| c.is_finite()) {
        return None;
    }
    let len = vec_norm(v);
    if len <= 1e-15 {
        return None;
    }
    Some(vec_scale(v, 1.0 / len))
}

/// Умножение матриц 3×3: `A · B`.
pub fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    std::array::from_fn(|row| {
        std::array::from_fn(|col| a[row][0] * b[0][col] + a[row][1] * b[1][col] + a[row][2] * b[2][col])
    })
}

/// Транспонирование матрицы 3×3.
pub fn mat3_transpose(m: &Mat3) -> Mat3 {
    std::array::from_fn(|row| std::array::from_fn(|col| m[col][row]))
}

/// Умножение матрицы 3×3 на вектор: `M · v`.
pub fn mat3_mul_vec(m: &Mat3, v: Vec3) -> Vec3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_vector_roundtrip_and_matrix_consistency() {
        let angles = [
            [0.0, 0.0, 0.0],
            [1e-11, -2e-11, 5e-12],
            [0.35, -0.72, 1.15],
            [std::f64::consts::FRAC_PI_2, 0.0, 0.0],
        ];
        for rot in angles {
            let q = UnitQuat::from_rotation_vector(rot);
            let m = q.to_matrix();
            let q_from_m = UnitQuat::from_matrix(&m);
            assert!(
                q.angular_distance(q_from_m) < 1e-12,
                "несогласованность матрицы и кватерниона для {rot:?}"
            );
            let probe = [0.4, -0.7, 1.2];
            let by_q = q.rotate_vec(probe);
            let by_m = mat3_mul_vec(&m, probe);
            for axis in 0..3 {
                assert!((by_q[axis] - by_m[axis]).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn geodesic_mean_stays_inside_convex_hull_and_handles_antipodal_sign() {
        let q1 = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], 0.2);
        let q2 = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], 1.2);
        // Поворачиваем на ±180°, чтобы проверить отсутствие перескока по знаку кватерниона.
        let near_pi_pos = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], 3.05);
        let near_pi_neg = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], -3.05);

        let mid = UnitQuat::geodesic_mean([(q1, 1.0), (q2, 1.0)]);
        let expected = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], 0.7);
        assert!(mid.angular_distance(expected) < 1e-10);

        let pi_mid = UnitQuat::geodesic_mean([(near_pi_pos, 1.0), (near_pi_neg, 1.0)]);
        let pi_axis = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::PI);
        assert!(pi_mid.angular_distance(pi_axis) < 1e-10);
    }

    #[test]
    fn swing_twist_separates_roll_about_z_from_pitch_yaw() {
        let swing_in = UnitQuat::from_rotation_vector([0.21, -0.13, 0.0]);
        for twist_in in [0.0, 0.4, -1.3, 3.0] {
            let q = swing_in.then(UnitQuat::from_axis_angle([0.0, 0.0, 1.0], twist_in));
            let (swing, twist) = q.swing_twist_z();
            assert!((twist - twist_in).abs() < 1e-12, "кручение {twist} вместо {twist_in}");
            let swing_vec = swing.to_rotation_vector();
            assert!(
                swing_vec[2].abs() < 1e-12,
                "в наклоне не должно остаться кручения: {swing_vec:?}"
            );
            assert!((swing_vec[0] - 0.21).abs() < 1e-12 && (swing_vec[1] + 0.13).abs() < 1e-12);
            let rebuilt = swing.then(UnitQuat::from_axis_angle([0.0, 0.0, 1.0], twist));
            assert!(rebuilt.angular_distance(q) < 1e-7);
        }
    }
}
