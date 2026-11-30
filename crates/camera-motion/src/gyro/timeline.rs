//! Лента показаний гироскопа: подготовка (сортировка, дубли, оси камеры), проверка покрытия
//! интервала и интегрирование поворота между двумя моментами.
//!
//! # Модель угловой скорости
//! Между соседними показаниями скорость линейно интерполируется, за краями ленты «держится»
//! крайнее значение (но только в пределах допуска дыры — это проверяет [`GyroTimeline::check_coverage`]).
//!
//! # Модель поворота
//! Датчик отдаёт скорость в осях ТЕЛА, поэтому ориентация растёт умножением справа:
//! `R(t+dt) = R(t) · exp(ω·dt)`. Поворот между моментами `a` и `b` — произведение малых поворотов
//! по подынтервалам слева направо по времени; это и есть `R(a)⁻¹ · R(b)` — поворот, записанный
//! в осях камеры момента `a`.

use std::time::Duration;

use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::GyroSample;

use super::rotation::{Quaternion, Vector3};
use crate::answer::GyroUnavailable;
use crate::geometry::GyroAxes;

/// Наносекунд в секунде: скорость в рад/с, время в нс.
const NANOS_PER_SECOND: f64 = 1e9;

/// Показание, уже переведённое в оси камеры.
#[derive(Debug, Clone, Copy)]
struct CameraSample {
    time_nanos: i64,
    velocity: Vector3,
}

/// Подготовленная лента показаний: по возрастанию времени, без дублей времени, в осях камеры.
#[derive(Debug, Clone)]
pub struct GyroTimeline {
    samples: Vec<CameraSample>,
}

impl GyroTimeline {
    /// Готовит копию показаний (входной срез не меняется).
    ///
    /// Решения о «грязных» входах (кольцо отвергает непорядок, но модуль обязан быть устойчив
    /// к любому срезу, например из файла серии):
    /// * показания не по порядку — стабильная сортировка копии по времени;
    /// * несколько показаний с одним временем — остаётся ПОСЛЕДНЕЕ из них по порядку во входе
    ///   (позднее записанное считаем исправлением);
    /// * показание с нечисловой скоростью (NaN/∞) выбрасывается, как будто его не было: оно даст
    ///   дыру и честный отказ, а не отравленный поворот.
    pub fn new(samples: &[GyroSample], axes: &GyroAxes) -> Self {
        let mut prepared: Vec<CameraSample> = samples
            .iter()
            .filter_map(|sample| {
                let device = [
                    f64::from(sample.velocity.x_rad_per_s),
                    f64::from(sample.velocity.y_rad_per_s),
                    f64::from(sample.velocity.z_rad_per_s),
                ];
                device
                    .iter()
                    .all(|component| component.is_finite())
                    .then(|| CameraSample {
                        time_nanos: sample.time.as_nanos(),
                        velocity: axes.to_camera(device),
                    })
            })
            .collect();
        // Стабильная сортировка сохраняет входной порядок среди равных времён.
        prepared.sort_by_key(|sample| sample.time_nanos);
        let mut unique: Vec<CameraSample> = Vec::with_capacity(prepared.len());
        for sample in prepared {
            match unique.last_mut() {
                Some(last) if last.time_nanos == sample.time_nanos => *last = sample,
                _ => unique.push(sample),
            }
        }
        Self { samples: unique }
    }

    /// Хватает ли показаний на интервал `[from_nanos, to_nanos]` (шкала гироскопа).
    ///
    /// * интервал нечисловой или перевёрнутый — [`GyroUnavailable::NonFiniteInterval`];
    /// * нет ни одного показания в пределах `max_gap` от интервала и нет показаний по обе его
    ///   стороны — [`GyroUnavailable::NoSamples`];
    /// * иначе любой промежуток больше `max_gap` между соседними показаниями, пересекающий
    ///   интервал, или непокрытый край шире `max_gap` — [`GyroUnavailable::Gap`] (граница
    ///   дыры — реальные показания или край интервала). Ровно `max_gap` — ещё не дыра.
    pub fn check_coverage(&self, from_nanos: f64, to_nanos: f64, max_gap: Duration) -> Result<(), GyroUnavailable> {
        // Нечисловой или перевёрнутый интервал не «покрыт», а испорчен: иначе сравнения с NaN ложны,
        // и все проверки ниже молча пропустили бы его.
        if !(from_nanos.is_finite() && to_nanos.is_finite() && from_nanos <= to_nanos) {
            return Err(GyroUnavailable::NonFiniteInterval);
        }
        let gap_nanos = i64::try_from(max_gap.as_nanos()).unwrap_or(i64::MAX);
        let gap = gap_nanos as f64;
        let (Some(first), Some(last)) = (self.samples.first(), self.samples.last()) else {
            return Err(GyroUnavailable::NoSamples);
        };
        let first_near = self
            .samples
            .partition_point(|sample| (sample.time_nanos as f64) < from_nanos - gap);
        let anything_near = self
            .samples
            .get(first_near)
            .is_some_and(|sample| sample.time_nanos as f64 <= to_nanos + gap);
        // Показания по обе стороны интервала — датчик «завис» на нём: это дыра между ближайшими
        // соседями (её найдёт цикл ниже), а не «показаний нет».
        let surrounds_interval = first.time_nanos as f64 <= from_nanos && last.time_nanos as f64 >= to_nanos;
        if !anything_near && !surrounds_interval {
            return Err(GyroUnavailable::NoSamples);
        }
        // Левый край: интервал начинается раньше первого показания дальше допуска.
        if first.time_nanos as f64 - from_nanos > gap {
            return Err(gap_between(from_nanos, first.time_nanos as f64));
        }
        // Внутри интервала: соседние показания дальше допуска (точное сравнение целых наносекунд).
        for pair in self.samples.windows(2) {
            let overlaps = pair[1].time_nanos as f64 > from_nanos && (pair[0].time_nanos as f64) < to_nanos;
            if overlaps && pair[1].time_nanos.saturating_sub(pair[0].time_nanos) > gap_nanos {
                return Err(gap_between(pair[0].time_nanos as f64, pair[1].time_nanos as f64));
            }
        }
        // Правый край: от последнего показания до конца интервала.
        if to_nanos - last.time_nanos as f64 > gap {
            return Err(gap_between(last.time_nanos as f64, to_nanos));
        }
        Ok(())
    }

    /// Поворот камеры между моментами `from_nanos` и `to_nanos` в осях камеры момента `from_nanos`
    /// (`R(from)⁻¹ · R(to)`). Если `to` раньше `from`, это обратный поворот. Перед вызовом
    /// покрытие интервала проверяют [`Self::check_coverage`]-ом.
    pub fn rotation_between(&self, from_nanos: f64, to_nanos: f64) -> Quaternion {
        if to_nanos < from_nanos {
            return self.rotation_between(to_nanos, from_nanos).inverse();
        }
        // Подынтервалы режутся по показаниям внутри (from, to): на каждом скорость линейна,
        // значит среднее значение на концах — её точный интеграл, а поворот вокруг одной «средней»
        // оси отличается от истинного на поправку Магнуса — коммутатор `h²·|ω₀ × ω₁|/12` (второй
        // порядок по шагу h). При h = 2,5 мс, |ω| ≈ 1 рад/с и изменении скорости 0,05 рад/с за шаг это
        // ≈ 3e-8 рад, на основной (f ≈ 2866 px) ≈ 1e-4 px — пренебрежимо.
        let first_inside = self
            .samples
            .partition_point(|sample| sample.time_nanos as f64 <= from_nanos);
        let after_last_inside = self
            .samples
            .partition_point(|sample| (sample.time_nanos as f64) < to_nanos);
        let mut rotation = Quaternion::IDENTITY;
        let mut step_start = from_nanos;
        let mut velocity_at_start = self.velocity_at(from_nanos);
        for inside in &self.samples[first_inside..after_last_inside.max(first_inside)] {
            let step_end = inside.time_nanos as f64;
            rotation = rotation.then(step_rotation(step_start, step_end, velocity_at_start, inside.velocity));
            step_start = step_end;
            velocity_at_start = inside.velocity;
        }
        let velocity_at_end = self.velocity_at(to_nanos);
        rotation.then(step_rotation(step_start, to_nanos, velocity_at_start, velocity_at_end))
    }

    /// Угловая скорость в момент `time_nanos`: линейная между показаниями, за краями — крайнее.
    fn velocity_at(&self, time_nanos: f64) -> Vector3 {
        let next = self
            .samples
            .partition_point(|sample| sample.time_nanos as f64 <= time_nanos);
        match (
            next.checked_sub(1).map(|index| self.samples[index]),
            self.samples.get(next).copied(),
        ) {
            (Some(previous), Some(following)) => {
                let span = (following.time_nanos - previous.time_nanos) as f64;
                let weight = (time_nanos - previous.time_nanos as f64) / span;
                std::array::from_fn(|axis| {
                    previous.velocity[axis] + weight * (following.velocity[axis] - previous.velocity[axis])
                })
            }
            (Some(only_side), None) | (None, Some(only_side)) => only_side.velocity,
            (None, None) => [0.0; 3],
        }
    }
}

/// Малый поворот за шаг `[start, end]` при линейно меняющейся скорости.
fn step_rotation(start_nanos: f64, end_nanos: f64, velocity_start: Vector3, velocity_end: Vector3) -> Quaternion {
    let seconds = (end_nanos - start_nanos) / NANOS_PER_SECOND;
    let rotation_vector: Vector3 =
        std::array::from_fn(|axis| (velocity_start[axis] + velocity_end[axis]) / 2.0 * seconds);
    Quaternion::from_rotation_vector(rotation_vector)
}

/// Дыра между двумя моментами шкалы гироскопа.
fn gap_between(missing_from_nanos: f64, missing_to_nanos: f64) -> GyroUnavailable {
    GyroUnavailable::Gap {
        missing_from: BoottimeNanos::from_nanos(missing_from_nanos.round() as i64),
        missing_to: BoottimeNanos::from_nanos(missing_to_nanos.round() as i64),
    }
}
