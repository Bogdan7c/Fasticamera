//! Геометрия камеры для движения: фокус и ось в пикселях буфера, связь осей гироскопа с осями
//! камеры, есть ли у объектива оптическая стабилизация и на сколько часы гироскопа сдвинуты
//! относительно меток кадров этой камеры. Поля закрыты: значения проходят проверку конструктором
//! (и при чтении из файла — тем же путём).
//!
//! # Оси
//! Гироскоп Android отдаёт угловую скорость в осях устройства: `x` вправо по экрану в естественной
//! (портретной) ориентации, `y` вверх по экрану, `z` из экрана к пользователю.
//! Модуль считает в осях камеры (как OpenCV): `x` вправо по буферу, `y` вниз по буферу, `z` вперёд,
//! в сцену. Связь задаёт [`GyroAxes`] — матрица поворота 3×3 «оси устройства → оси камеры».
//! Её выводит [`GyroAxes::derived`] из ориентации сенсора и направления камеры; замер сессии 04
//! (`motion-calibration`) сверяет вывод с картинкой: оси Camera2 этого телефона уже не раз врали.

use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use serde::{Deserialize, Serialize};

use crate::matrix3::{Matrix3, multiply};
use crate::units::{BufferPoint, ClockOffset};

/// Допуск проверки «матрица — собственный поворот»: `|MᵀM − I|` и `|det M − 1|` по элементу. Оси
/// выводятся из четвертей оборота (точные ±1/0) или из замера с округлением — 1e-6 с запасом.
const ROTATION_TOLERANCE: f64 = 1e-6;

/// Матрица 3×3 «угловая скорость в осях устройства → в осях камеры» (строки — оси камеры).
/// Всегда собственный поворот (ортонормированная, определитель +1): отражение перевернуло бы знак
/// поворота вокруг оптической оси.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Matrix3", into = "Matrix3")]
pub struct GyroAxes {
    device_to_camera: Matrix3,
}

/// Матрица осей — не собственный поворот.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum GyroAxesError {
    #[error("в матрице осей есть нечисловые значения")]
    NotFinite,
    #[error("матрица осей не ортонормирована (отклонение {deviation:e})")]
    NotOrthonormal { deviation: f64 },
    #[error("матрица осей — отражение (определитель {determinant}), а не поворот")]
    Reflection { determinant: f64 },
}

impl TryFrom<Matrix3> for GyroAxes {
    type Error = GyroAxesError;

    fn try_from(matrix: Matrix3) -> Result<Self, Self::Error> {
        Self::from_matrix(matrix)
    }
}

impl From<GyroAxes> for Matrix3 {
    fn from(axes: GyroAxes) -> Self {
        axes.device_to_camera
    }
}

/// Направление в плоскости экрана в осях устройства `(x, y)`.
type ScreenDirection = [f64; 2];

impl GyroAxes {
    /// Выводит оси из ориентации сенсора и направления камеры.
    ///
    /// Кадр «прямо» (повёрнутый по часовой на `orientation`) смотрит так:
    /// * задняя камера — вправо по кадру = `+x` устройства, вниз = `−y`, вперёд = `−z`;
    /// * фронтальная — вправо по кадру = `−x` устройства (кадр сенсора не зеркалится), вниз = `−y`,
    ///   вперёд = `+z`.
    ///
    /// Буфер получается из кадра «прямо» поворотом ПРОТИВ часовой на `orientation`, поэтому
    /// «вправо по буферу» — это направление кадра «прямо» из ряда «вправо → вниз → влево → вверх»
    /// с шагом `orientation / 90°`, а «вниз по буферу» — следующее в том же ряду.
    /// Фронт сверяется замером (сессия 04): соглашение зеркала у вендоров разное.
    pub fn derived(orientation: SensorOrientation, facing: LensFacing) -> Self {
        let (upright_right, upright_down, forward_z): (ScreenDirection, ScreenDirection, f64) = match facing {
            LensFacing::Front => ([-1.0, 0.0], [0.0, -1.0], 1.0),
            LensFacing::Back | LensFacing::External => ([1.0, 0.0], [0.0, -1.0], -1.0),
        };
        let negate = |direction: ScreenDirection| [-direction[0], -direction[1]];
        let cycle = [upright_right, upright_down, negate(upright_right), negate(upright_down)];
        let turns = orientation.quarter_turns_clockwise() as usize;
        let buffer_right = cycle[turns % 4];
        let buffer_down = cycle[(turns + 1) % 4];
        Self {
            device_to_camera: [
                [buffer_right[0], buffer_right[1], 0.0],
                [buffer_down[0], buffer_down[1], 0.0],
                [0.0, 0.0, forward_z],
            ],
        }
    }

    /// Оси из готовой матрицы (например, из замера); проверяется, что это собственный поворот.
    pub fn from_matrix(device_to_camera: Matrix3) -> Result<Self, GyroAxesError> {
        if !device_to_camera.iter().flatten().all(|value| value.is_finite()) {
            return Err(GyroAxesError::NotFinite);
        }
        let transposed: Matrix3 =
            std::array::from_fn(|row| std::array::from_fn(|column| device_to_camera[column][row]));
        let gram = multiply(&transposed, &device_to_camera);
        let deviation = (0..3)
            .flat_map(|row| (0..3).map(move |column| (row, column)))
            .map(|(row, column)| (gram[row][column] - if row == column { 1.0 } else { 0.0 }).abs())
            .fold(0.0, f64::max);
        if deviation > ROTATION_TOLERANCE {
            return Err(GyroAxesError::NotOrthonormal { deviation });
        }
        let determinant = determinant(&device_to_camera);
        if (determinant - 1.0).abs() > ROTATION_TOLERANCE {
            return Err(GyroAxesError::Reflection { determinant });
        }
        Ok(Self { device_to_camera })
    }

    /// Матрица «оси устройства → оси камеры» (строки — оси камеры).
    pub fn matrix(&self) -> Matrix3 {
        self.device_to_camera
    }

    /// Переводит вектор (угловую скорость или малый угол) из осей устройства в оси камеры.
    pub fn to_camera(&self, device: [f64; 3]) -> [f64; 3] {
        let row = |index: usize| {
            let coefficients = self.device_to_camera[index];
            coefficients[0] * device[0] + coefficients[1] * device[1] + coefficients[2] * device[2]
        };
        [row(0), row(1), row(2)]
    }
}

/// Оптическая стабилизация объектива с точки зрения модуля движения.
///
/// Сдвиг линзы на этом телефоне не читается (denoise 01: `OIS_SAMPLES` пуст), поэтому при
/// включённой стабилизации гироскоп предсказывает движение картинки плохо: линза уже погасила
/// часть дрожания (замер 04: на основной ≈ 90 %). Тогда гироскоп — подсказка для поиска, а ответ
/// даёт картинка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpticalStabilization {
    /// Стабилизации нет или она выключена: гироскоп описывает движение картинки сам.
    Absent,
    /// Стабилизация работает, а её сдвиг не отдаётся: гироскопу одному верить нельзя.
    ActiveUnreported,
}

/// Определитель матрицы 3×3.
fn determinant(m: &Matrix3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// Геометрия камеры в пикселях RAW-буфера и время её кадров относительно гироскопа.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "CameraGeometrySpec", into = "CameraGeometrySpec")]
pub struct CameraGeometry {
    focal_px: f64,
    principal_point: BufferPoint,
    gyro_axes: GyroAxes,
    stabilization: OpticalStabilization,
    clock_offset: ClockOffset,
}

/// Части геометрии камеры (именованные поля для проверяющего конструктора).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraGeometrySpec {
    /// Фокусное расстояние в пикселях буфера (модель «точечной камеры», без искажений).
    pub focal_px: f64,
    /// Оптическая ось в пикселях буфера.
    pub principal_point: BufferPoint,
    /// Оси гироскопа → оси камеры.
    pub gyro_axes: GyroAxes,
    /// Стабилизация объектива.
    pub stabilization: OpticalStabilization,
    /// Поправка часов гироскопа к меткам кадров ЭТОЙ камеры (замер denoise 04, профиль устройства).
    /// Свойство камеры, а не общая настройка: так её нельзя «забыть скопировать» из профиля.
    pub clock_offset: ClockOffset,
}

/// Геометрия непригодна: модуль не делает вид, что знает камеру.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum GeometryError {
    #[error("фокус {focal_px} px не положителен или не число")]
    NonPositiveFocal { focal_px: f64 },
    #[error("ось ({x}, {y}) не число")]
    PrincipalPointNotFinite { x: f64, y: f64 },
}

impl TryFrom<CameraGeometrySpec> for CameraGeometry {
    type Error = GeometryError;

    fn try_from(spec: CameraGeometrySpec) -> Result<Self, Self::Error> {
        Self::new(spec)
    }
}

impl From<CameraGeometry> for CameraGeometrySpec {
    fn from(geometry: CameraGeometry) -> Self {
        Self {
            focal_px: geometry.focal_px,
            principal_point: geometry.principal_point,
            gyro_axes: geometry.gyro_axes,
            stabilization: geometry.stabilization,
            clock_offset: geometry.clock_offset,
        }
    }
}

impl CameraGeometry {
    /// Проверяет числа геометрии; оси проверены своим конструктором, стабилизация — перечисление.
    pub fn new(spec: CameraGeometrySpec) -> Result<Self, GeometryError> {
        if !(spec.focal_px.is_finite() && spec.focal_px > 0.0) {
            return Err(GeometryError::NonPositiveFocal {
                focal_px: spec.focal_px,
            });
        }
        let point = spec.principal_point;
        if !(point.x.is_finite() && point.y.is_finite()) {
            return Err(GeometryError::PrincipalPointNotFinite { x: point.x, y: point.y });
        }
        Ok(Self {
            focal_px: spec.focal_px,
            principal_point: point,
            gyro_axes: spec.gyro_axes,
            stabilization: spec.stabilization,
            clock_offset: spec.clock_offset,
        })
    }

    /// Та же камера с другой поправкой часов (перебор поправки при замере сдвига часов).
    pub fn with_clock_offset(self, clock_offset: ClockOffset) -> Self {
        Self { clock_offset, ..self }
    }

    /// Фокусное расстояние в пикселях буфера.
    pub fn focal_px(&self) -> f64 {
        self.focal_px
    }

    /// Оптическая ось в пикселях буфера.
    pub fn principal_point(&self) -> BufferPoint {
        self.principal_point
    }

    /// Оси гироскопа → оси камеры.
    pub fn gyro_axes(&self) -> &GyroAxes {
        &self.gyro_axes
    }

    /// Стабилизация объектива.
    pub fn stabilization(&self) -> OpticalStabilization {
        self.stabilization
    }

    /// Поправка часов гироскопа к меткам кадров этой камеры.
    pub fn clock_offset(&self) -> ClockOffset {
        self.clock_offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_camera_rotated_90_maps_device_axes_like_the_wide_camera_measurement() {
        // Замер 04 на ширике (стабилизации нет): сдвиг по x буфера ∝ +θx устройства, по y ∝ −θy.
        // Поворот вокруг оси y камеры даёт сдвиг по x буфера, вокруг оси x — по y (с обратным
        // знаком), поэтому ось y камеры = −x устройства, ось x камеры = −y устройства.
        let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
        assert_eq!(axes.to_camera([1.0, 0.0, 0.0]), [0.0, -1.0, 0.0]);
        assert_eq!(axes.to_camera([0.0, 1.0, 0.0]), [-1.0, 0.0, 0.0]);
        assert_eq!(
            axes.to_camera([0.0, 0.0, 1.0]),
            [0.0, 0.0, -1.0],
            "задняя камера смотрит от экрана"
        );
    }

    #[test]
    fn derived_axes_are_proper_rotations_for_every_orientation_and_facing() {
        let orientations = [
            SensorOrientation::Degrees0,
            SensorOrientation::Degrees90,
            SensorOrientation::Degrees180,
            SensorOrientation::Degrees270,
        ];
        for facing in [LensFacing::Back, LensFacing::Front] {
            for orientation in orientations {
                let m = GyroAxes::derived(orientation, facing).matrix();
                // Отражение (det = −1) перевернуло бы знак поворота вокруг оптической оси.
                assert_eq!(determinant(&m), 1.0, "{facing:?} {orientation:?}");
                // Выведенные оси проходят ту же проверку, что и оси из файла.
                assert_eq!(GyroAxes::from_matrix(m), Ok(GyroAxes::derived(orientation, facing)));
            }
        }
    }

    #[test]
    fn every_orientation_rotates_the_buffer_axes_by_quarter_turns() {
        // Ожидания выведены вручную: кадр «прямо» поворачивается по часовой на ориентацию; буфер
        // «вправо» — направление кадра «прямо» из ряда вправо → вниз → влево → вверх.
        let back = |orientation| GyroAxes::derived(orientation, LensFacing::Back);
        // 180°: буфер вверх ногами — вправо по буферу = −x устройства, вниз по буферу = +y устройства.
        assert_eq!(
            back(SensorOrientation::Degrees180).to_camera([1.0, 0.0, 0.0]),
            [-1.0, 0.0, 0.0]
        );
        assert_eq!(
            back(SensorOrientation::Degrees180).to_camera([0.0, 1.0, 0.0]),
            [0.0, 1.0, 0.0]
        );
        // 270°: вправо по буферу = +y устройства (вверх по экрану), вниз по буферу = +x устройства.
        assert_eq!(
            back(SensorOrientation::Degrees270).to_camera([0.0, 1.0, 0.0]),
            [1.0, 0.0, 0.0]
        );
        assert_eq!(
            back(SensorOrientation::Degrees270).to_camera([1.0, 0.0, 0.0]),
            [0.0, 1.0, 0.0]
        );
    }

    #[test]
    fn front_camera_looks_at_the_user_with_an_unmirrored_buffer() {
        // Фронт этого телефона — ориентация 270°. Кадр «прямо» не зеркален: его «вправо» = −x
        // устройства, «вниз» = −y. Ряд «вправо → вниз → влево → вверх» с шагом 3 даёт:
        // вправо по буферу = «вверх» кадра прямо = +y устройства, вниз по буферу = «вправо» = −x.
        // Знак зеркала фронта сверяет замер 04 (`motion-calibration`), этот тест закрепляет вывод.
        let front = GyroAxes::derived(SensorOrientation::Degrees270, LensFacing::Front);
        assert_eq!(
            front.to_camera([0.0, 0.0, 1.0]),
            [0.0, 0.0, 1.0],
            "фронт смотрит из экрана"
        );
        assert_eq!(front.to_camera([0.0, 1.0, 0.0]), [1.0, 0.0, 0.0]);
        assert_eq!(front.to_camera([-1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn upright_back_camera_keeps_screen_axes() {
        let axes = GyroAxes::derived(SensorOrientation::Degrees0, LensFacing::Back);
        assert_eq!(axes.to_camera([1.0, 0.0, 0.0]), [1.0, 0.0, 0.0]);
        assert_eq!(
            axes.to_camera([0.0, 1.0, 0.0]),
            [0.0, -1.0, 0.0],
            "вверх по экрану = вверх по кадру"
        );
    }

    fn spec(focal_px: f64, principal_point: BufferPoint) -> CameraGeometrySpec {
        CameraGeometrySpec {
            focal_px,
            principal_point,
            gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
            stabilization: OpticalStabilization::Absent,
            clock_offset: ClockOffset::from_nanos(3_000_000),
        }
    }

    #[test]
    fn geometry_rejects_non_positive_focal_and_non_finite_axis() {
        let axis = BufferPoint::new(10.0, 10.0);
        assert_eq!(
            CameraGeometry::new(spec(0.0, axis)),
            Err(GeometryError::NonPositiveFocal { focal_px: 0.0 })
        );
        assert!(matches!(
            CameraGeometry::new(spec(100.0, BufferPoint::new(f64::NAN, 1.0))),
            Err(GeometryError::PrincipalPointNotFinite { .. })
        ));
        let geometry = CameraGeometry::new(spec(100.0, axis)).expect("годная геометрия");
        assert_eq!(geometry.clock_offset(), ClockOffset::from_nanos(3_000_000));
        assert_eq!(
            geometry.with_clock_offset(ClockOffset::ZERO).clock_offset(),
            ClockOffset::ZERO
        );
    }

    #[test]
    fn geometry_from_file_goes_through_the_same_checks() {
        let good = serde_json::to_string(&spec(100.0, BufferPoint::new(1.0, 2.0))).expect("сериализуется");
        let parsed: CameraGeometry = serde_json::from_str(&good).expect("годная геометрия читается");
        assert_eq!(parsed.focal_px(), 100.0);
        let bad = good.replace("\"focal_px\":100.0", "\"focal_px\":0.0");
        assert_ne!(bad, good, "замена фокуса в тексте сработала");
        assert!(serde_json::from_str::<CameraGeometry>(&bad).is_err());
    }

    #[test]
    fn axes_that_are_not_a_proper_rotation_are_rejected() {
        let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(GyroAxes::from_matrix(identity).is_ok());
        let mirrored = [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(matches!(
            GyroAxes::from_matrix(mirrored),
            Err(GyroAxesError::Reflection { .. })
        ));
        let scaled = [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(matches!(
            GyroAxes::from_matrix(scaled),
            Err(GyroAxesError::NotOrthonormal { .. })
        ));
        let with_nan = [[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(GyroAxes::from_matrix(with_nan), Err(GyroAxesError::NotFinite));
        // Из файла — тот же путь проверки.
        assert!(serde_json::from_str::<GyroAxes>("[[-1,0,0],[0,1,0],[0,0,1]]").is_err());
        assert!(serde_json::from_str::<GyroAxes>("[[1,0,0],[0,1,0],[0,0,1]]").is_ok());
    }
}
