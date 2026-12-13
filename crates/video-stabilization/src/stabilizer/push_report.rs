//! Отчёт о подаче кадра ([`PushReport`]): факты, известные в момент [`crate::VideoStabilizer::push_frame`].
//!
//! Отчёт ничего не решает и ничего не считает заново: числа берутся из тех же расчётов, которыми стабилизатор
//! пользуется сам (покрытие гироскопом, шаг поворота между кадрами, приём показания гравитации). Журнал
//! только читает отчёт; стабилизатор от него не зависит.

use camera_motion::{GyroAxes, GyroUnavailable};

use crate::gyro_integrator::{CoverageInspection, GyroWindowStats, device_quat_to_camera};
use crate::horizon::{GravityOutcome, HorizonUpdate};
use crate::rotation::UnitQuat;

/// Покрыт ли гироскопом интервал кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroCoverage {
    /// Интервал покрыт без дыр шире допуска.
    Ok,
    /// Ни одного показания рядом с интервалом.
    NoSamples,
    /// Внутри интервала дыра шире допуска: показаний нет между этими моментами.
    Gap {
        /// Начало дыры (последний отсчёт перед ней), нс.
        from_ns: i64,
        /// Конец дыры (первый отсчёт после неё), нс.
        to_ns: i64,
    },
    /// Время кадра нечисловое: интегрировать нечего.
    NonFinite,
}

impl GyroCoverage {
    /// Переводит вердикт проверки покрытия в отчётную форму.
    pub(crate) fn from_verdict(verdict: Result<(), GyroUnavailable>) -> Self {
        match verdict {
            Ok(()) => Self::Ok,
            Err(GyroUnavailable::NoSamples) => Self::NoSamples,
            Err(GyroUnavailable::Gap {
                missing_from,
                missing_to,
            }) => Self::Gap {
                from_ns: missing_from.as_nanos(),
                to_ns: missing_to.as_nanos(),
            },
            Err(GyroUnavailable::NonFiniteInterval) => Self::NonFinite,
        }
    }
}

/// Что стало с показанием гравитации для горизонта этого кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GravityGate {
    /// Показание принято и вошло в оценку вертикали.
    Used,
    /// Показание слишком старое (старше `0.5 с` относительно кадра) и отвергнуто.
    Stale,
    /// Модуль вектора далеко от `9.81 м/с²` (удар, бег): показание отвергнуто.
    BadMagnitude,
    /// Показание не подавалось, а горизонт для кадра нужен.
    Absent,
    /// Горизонт для этого кадра не удерживается (режим без горизонта, фронтальная камера): показание
    /// стабилизатору не нужно, что бы с ним ни случилось.
    NotNeeded,
}

impl GravityGate {
    /// Исход приёма показания с учётом того, нужен ли горизонт этому кадру.
    pub(crate) const fn from_outcome(outcome: GravityOutcome, horizon_needed: bool) -> Self {
        if !horizon_needed {
            return Self::NotNeeded;
        }
        match outcome {
            GravityOutcome::Used => Self::Used,
            GravityOutcome::Stale => Self::Stale,
            GravityOutcome::BadMagnitude => Self::BadMagnitude,
            GravityOutcome::Absent => Self::Absent,
        }
    }
}

/// Измеренный поворот между кадрами в том виде, в каком он уже лежит у стабилизатора. Вектор поворота
/// из него считается по запросу ([`PushReport::step_rotation_rad`]): кадр без журнала только копирует
/// кватернион (и оси камеры), а `atan2` и пересчёт осей не тратит.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MeasuredStep {
    /// Движение не измерялось (дыра в гироскопе): нулевой поворот.
    NotMeasured,
    /// Поворот камеры в осях камеры.
    InCameraAxes(UnitQuat),
    /// Поворот корпуса в осях устройства и оси камеры, в которые его надо перевести (режим `Off`).
    InDeviceAxes { step: UnitQuat, axes: GyroAxes },
}

impl MeasuredStep {
    fn rotation_vector_in_camera_axes(self) -> [f64; 3] {
        match self {
            Self::NotMeasured => [0.0; 3],
            Self::InCameraAxes(step) => step.to_rotation_vector(),
            Self::InDeviceAxes { step, axes } => device_quat_to_camera(step, &axes).to_rotation_vector(),
        }
    }
}

/// Факты подачи одного кадра: покрытие гироскопом, измеренное движение, исход гравитации.
///
/// Отчёт относится к кадру, поданному **последним** вызовом `push_frame` (не к кадру, который этот вызов
/// выдал на выходе: выход отстаёт на глубину `look-ahead`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PushReport {
    /// Покрыт ли гироскопом интервал кадра.
    pub coverage: GyroCoverage,
    /// Начало проверенного интервала, нс: наименьшее из «первая строка, последняя строка, центр прошлого
    /// кадра». Для нечислового интервала — `0`.
    pub window_from_ns: i64,
    /// Конец проверенного интервала, нс (наибольшее из тех же трёх моментов). Для нечислового интервала — `0`.
    pub window_to_ns: i64,
    /// Факты об отсчётах гироскопа внутри интервала.
    pub gyro_window: GyroWindowStats,
    /// Измеренный поворот камеры от прошлого кадра к этому (см. [`Self::step_rotation_rad`]).
    measured_step: MeasuredStep,
    /// Время между центрами экспозиции прошлого и этого кадра, нс (`0` для первого кадра).
    pub step_dt_ns: i64,
    /// Исход показания гравитации для горизонта.
    pub gravity: GravityGate,
    /// Возраст показания гравитации относительно кадра, нс (положительный — показание старше кадра).
    /// `None`, если показание не подавалось.
    pub gravity_age_ns: Option<i64>,
}

/// Исходные величины отчёта: всё это стабилизатор уже держит в руках в момент подачи кадра.
pub(crate) struct PushReportInputs {
    /// Проверка покрытия интервала кадра.
    pub inspection: CoverageInspection,
    /// Интервал проверки, нс (как число с плавающей точкой — так он считается в стабилизаторе).
    pub window_ns: (f64, f64),
    /// Поворот между кадрами по гироскопу.
    pub measured_step: MeasuredStep,
    /// Время между центрами кадров, нс.
    pub step_dt_ns: f64,
    /// Итог обновления вертикали по гравитации.
    pub horizon_update: HorizonUpdate,
    /// Нужен ли горизонт этому кадру.
    pub horizon_needed: bool,
}

impl PushReport {
    /// Измеренный (по гироскопу) поворот камеры от прошлого кадра к этому: вектор поворота `(x, y, z)`,
    /// радианы, в осях **камеры** (`x` вправо, `y` вниз, `z` в сцену; правая тройка). До поправки на OIS.
    /// При дыре в гироскопе — нули: движение не подделывается. Считается по запросу.
    #[must_use]
    pub fn step_rotation_rad(&self) -> [f64; 3] {
        self.measured_step.rotation_vector_in_camera_axes()
    }

    pub(crate) fn new(inputs: PushReportInputs) -> Self {
        let coverage = GyroCoverage::from_verdict(inputs.inspection.verdict);
        // Нечисловой интервал — единственный случай, когда границы не числа: честно отдаём нули и
        // отдельным признаком `NonFinite` говорим, что цифрам верить нельзя.
        let nanos_or_zero = |value: f64| if value.is_finite() { value.round() as i64 } else { 0 };
        Self {
            coverage,
            window_from_ns: nanos_or_zero(inputs.window_ns.0),
            window_to_ns: nanos_or_zero(inputs.window_ns.1),
            gyro_window: inputs.inspection.window,
            measured_step: inputs.measured_step,
            step_dt_ns: nanos_or_zero(inputs.step_dt_ns),
            gravity: GravityGate::from_outcome(inputs.horizon_update.gravity, inputs.horizon_needed),
            gravity_age_ns: inputs.horizon_update.gravity_age_ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::ids::LensFacing;

    use super::*;

    fn bits(vector: [f64; 3]) -> [u64; 3] {
        vector.map(f64::to_bits)
    }

    #[test]
    fn lazy_step_rotation_gives_the_bits_of_the_direct_computation() {
        let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
        for rotation in [[0.01, -0.02, 0.003], [0.3, 0.1, -0.4], [1e-9, 0.0, 2e-9], [0.0; 3]] {
            let step = UnitQuat::from_rotation_vector(rotation);
            assert_eq!(
                bits(MeasuredStep::InCameraAxes(step).rotation_vector_in_camera_axes()),
                bits(step.to_rotation_vector())
            );
            assert_eq!(
                bits(MeasuredStep::InDeviceAxes { step, axes }.rotation_vector_in_camera_axes()),
                bits(device_quat_to_camera(step, &axes).to_rotation_vector())
            );
        }
        assert_eq!(MeasuredStep::NotMeasured.rotation_vector_in_camera_axes(), [0.0; 3]);
    }
}
