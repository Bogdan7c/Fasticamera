//! Сценарий движения телефона для стенда: известный поворот по осям устройства, дыры гироскопа и наклон (гравитация).
//!
//! Сценарий задан УГЛОМ как функцией времени (а не набором отсчётов), поэтому тест считает ожидание независимо от
//! стабилизатора: поворот камеры в любой момент — аналитическая формула, а не интегрирование тех же отсчётов. Скорость
//! для источника — точная производная угла. Время сценария — секунды от метки первого кадра стенда (`GRAY_TS`), та же
//! шкала, что у меток сенсора и отсчётов (общий BOOTTIME).

use shell_contract::gravity::GravityVector;
use shell_contract::motion::AngularVelocity;

use crate::denoise_rig::MotionScript;
use crate::viewfinder_rig::GRAY_TS;

/// Ускорение свободного падения для вектора гравитации сценария, м/с².
const GRAVITY_MPS2: f32 = 9.81;

/// Матрица «оси устройства Android → оси камеры» стенда (задняя камера, сенсор `Degrees90`), выведенная ВРУЧНУЮ из
/// правила «буфер получается из кадра прямо поворотом против часовой на ориентацию»: «вправо по буферу» = −y устройства,
/// «вниз по буферу» = −x устройства, оптическая ось камеры смотрит от экрана (−z устройства). Сквозной тест сверяет её
/// с матрицей, которую стабилизатор записал в журнал: расхождение — повод остановиться, а не подгонять ожидание.
pub const CAMERA_FROM_DEVICE: [[f64; 3]; 3] = [[0.0, -1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, -1.0]];

/// Ось устройства Android (x — вправо по экрану, y — вверх по экрану, z — из экрана к пользователю).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAxis {
    X,
    Y,
    Z,
}

impl DeviceAxis {
    fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// Одно слагаемое угла поворота вокруг оси (малые углы: слагаемые разных осей независимы).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MotionTerm {
    /// Синусоидальная тряска `угол = A·sin(2π·f·t)`, начиная с `starts_at_s` (до него поворота нет).
    Shake {
        amplitude_rad: f64,
        frequency_hz: f64,
        starts_at_s: f64,
    },
    /// «Рывок»: поворот ровно на `total_rad` с постоянной скоростью за `duration_s` от `starts_at_s`; дальше камера стоит
    /// в новом положении.
    Flick {
        total_rad: f64,
        starts_at_s: f64,
        duration_s: f64,
    },
}

impl MotionTerm {
    /// Угол слагаемого в момент `t_s`, рад.
    fn angle(self, t_s: f64) -> f64 {
        match self {
            Self::Shake {
                amplitude_rad,
                frequency_hz,
                starts_at_s,
            } => {
                if t_s < starts_at_s {
                    return 0.0;
                }
                amplitude_rad * (std::f64::consts::TAU * frequency_hz * (t_s - starts_at_s)).sin()
            }
            Self::Flick {
                total_rad,
                starts_at_s,
                duration_s,
            } => total_rad * ((t_s - starts_at_s) / duration_s).clamp(0.0, 1.0),
        }
    }

    /// Угловая скорость слагаемого в момент `t_s` (точная производная [`Self::angle`]), рад/с.
    fn rate(self, t_s: f64) -> f64 {
        match self {
            Self::Shake {
                amplitude_rad,
                frequency_hz,
                starts_at_s,
            } => {
                if t_s < starts_at_s {
                    return 0.0;
                }
                let omega = std::f64::consts::TAU * frequency_hz;
                amplitude_rad * omega * (omega * (t_s - starts_at_s)).cos()
            }
            Self::Flick {
                total_rad,
                starts_at_s,
                duration_s,
            } => {
                if (starts_at_s..starts_at_s + duration_s).contains(&t_s) {
                    total_rad / duration_s
                } else {
                    0.0
                }
            }
        }
    }
}

/// Интервал времени сценария, в котором датчик молчит: отсчётов с `from_s <= t < to_s` нет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GyroHole {
    pub from_s: f64,
    pub to_s: f64,
}

/// Наклон телефона (крен камеры по часовой для зрителя буфера), по которому строится вектор гравитации.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tilt {
    /// Постоянный крен.
    Constant { degrees: f64 },
    /// Качание крена `A·sin(2π·f·t)`.
    Sway { amplitude_deg: f64, frequency_hz: f64 },
}

impl Tilt {
    fn degrees(self, t_s: f64) -> f64 {
        match self {
            Self::Constant { degrees } => degrees,
            Self::Sway {
                amplitude_deg,
                frequency_hz,
            } => amplitude_deg * (std::f64::consts::TAU * frequency_hz * t_s).sin(),
        }
    }
}

/// Сценарий: известный поворот, дыры гироскопа и (по желанию) гравитация.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GyroScenario {
    terms: Vec<(DeviceAxis, MotionTerm)>,
    holes: Vec<GyroHole>,
    tilt: Option<Tilt>,
}

impl GyroScenario {
    /// Телефон стоит: нулевой гироскоп, без дыр и без гравитации.
    pub fn still() -> Self {
        Self::default()
    }

    /// Добавляет слагаемое поворота вокруг оси устройства.
    #[must_use]
    pub fn with_motion(mut self, axis: DeviceAxis, term: MotionTerm) -> Self {
        self.terms.push((axis, term));
        self
    }

    /// Добавляет дыру: датчик молчит в `[from_s, to_s)`.
    #[must_use]
    pub fn with_hole(mut self, from_s: f64, to_s: f64) -> Self {
        self.holes.push(GyroHole { from_s, to_s });
        self
    }

    /// Задаёт наклон телефона: источник начинает отдавать гравитацию (для режима `Horizon`).
    #[must_use]
    pub fn with_tilt(mut self, tilt: Tilt) -> Self {
        self.tilt = Some(tilt);
        self
    }

    /// Секунды сценария момента `time_ns` (BOOTTIME нс).
    pub fn seconds_of(time_ns: i64) -> f64 {
        (time_ns - GRAY_TS) as f64 / 1e9
    }

    /// Дыры сценария в абсолютных наносекундах `(from, to)`.
    pub fn holes_ns(&self) -> Vec<(i64, i64)> {
        self.holes
            .iter()
            .map(|hole| {
                (
                    GRAY_TS + (hole.from_s * 1e9).round() as i64,
                    GRAY_TS + (hole.to_s * 1e9).round() as i64,
                )
            })
            .collect()
    }

    /// Накопленный поворот телефона в осях УСТРОЙСТВА (вектор малых углов) в момент `t_s`, рад.
    pub fn device_angle_rad(&self, t_s: f64) -> [f64; 3] {
        let mut angle = [0.0; 3];
        for (axis, term) in &self.terms {
            angle[axis.index()] += term.angle(t_s);
        }
        angle
    }

    /// Накопленный поворот КАМЕРЫ в её осях (x вправо, y вниз, z в сцену) в момент `t_s`, рад: матрица
    /// [`CAMERA_FROM_DEVICE`] применяется к повороту устройства.
    pub fn camera_pose_rad(&self, t_s: f64) -> [f64; 3] {
        let device = self.device_angle_rad(t_s);
        std::array::from_fn(|row| {
            (0..3)
                .map(|column| CAMERA_FROM_DEVICE[row][column] * device[column])
                .sum()
        })
    }

    /// Угловая скорость устройства в момент `t_s`, рад/с (оси устройства).
    pub fn device_rate_rad_per_s(&self, t_s: f64) -> [f64; 3] {
        let mut rate = [0.0; 3];
        for (axis, term) in &self.terms {
            rate[axis.index()] += term.rate(t_s);
        }
        rate
    }

    /// В момент `t_s` датчик молчит.
    fn in_hole(&self, t_s: f64) -> bool {
        self.holes.iter().any(|hole| (hole.from_s..hole.to_s).contains(&t_s))
    }
}

impl MotionScript for GyroScenario {
    fn velocity_at(&self, time_ns: i64) -> Option<AngularVelocity> {
        let t_s = Self::seconds_of(time_ns);
        if self.in_hole(t_s) {
            return None;
        }
        let rate = self.device_rate_rad_per_s(t_s);
        Some(AngularVelocity {
            x_rad_per_s: rate[0] as f32,
            y_rad_per_s: rate[1] as f32,
            z_rad_per_s: rate[2] as f32,
        })
    }

    /// Вертикаль в осях устройства для крена `θ` — `(cos θ, sin θ, 0)`: при `θ = 0` «верх мира» — `+x` устройства
    /// (альбом, сенсор `Degrees90`); тот же вектор у модульных тестов трекера вертикали `video-stabilization`.
    fn gravity_at(&self, time_ns: i64) -> Option<GravityVector> {
        let tilt = self.tilt?;
        let theta = tilt.degrees(Self::seconds_of(time_ns)).to_radians();
        Some(GravityVector {
            x: GRAVITY_MPS2 * theta.cos() as f32,
            y: GRAVITY_MPS2 * theta.sin() as f32,
            z: 0.0,
        })
    }
}
