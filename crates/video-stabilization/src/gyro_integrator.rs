//! Потоковый интегратор показаний 400 Гц гироскопа в осях устройства.
//!
//! Интегрирование ведётся в единых **осях устройства Android** (а не конкретной камеры),
//! потому что все объективы (`cam2`, `cam3`, `cam1`) закреплены на одном жёстком корпусе
//! и делят один гироскоп BMI26x (`~402 Гц`, `CLOCK_BOOTTIME`). Благодаря этому при смене
//! объектива `wide ↔ ultrawide` ориентация корпуса непрерывна без скачка траектории, а в оси
//! активной камеры переводится только в момент проекции: `R_cam = A · R_dev · Aᵀ`
//! (где `A = GyroAxes::matrix()`).

use std::collections::VecDeque;
use std::time::Duration;

use camera_motion::{GyroAxes, GyroUnavailable};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{GyroSample, MotionRing};

use crate::rotation::{UnitQuat, Vec3, mat3_mul, mat3_transpose, vec_scale};

/// Наносекунд в одной секунде.
const NANOS_PER_SECOND: f64 = 1e9;

/// Максимальная длина хранимой ленты показаний (~3 с при 400 Гц с запасом).
const DEFAULT_MAX_SAMPLES: usize = 1_500;

/// Очищенное показание гироскопа в осях устройства (`f64`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct DeviceGyroSample {
    time_nanos: i64,
    velocity: Vec3,
}

/// Факты об отсчётах гироскопа внутри проверенного интервала кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GyroWindowStats {
    /// Сколько отсчётов лежит внутри интервала (границы включены).
    pub samples: u32,
    /// Время первого отсчёта внутри интервала, нс (`None`, если внутри отсчётов нет).
    pub first_ns: Option<i64>,
    /// Время последнего отсчёта внутри интервала, нс (`None`, если внутри отсчётов нет).
    pub last_ns: Option<i64>,
    /// Наибольший промежуток между соседними отсчётами, перекрывающими интервал, нс. В пару входят и отсчёты,
    /// стоящие чуть снаружи интервала, — именно по ним решается, есть ли дыра. `None`, если таких пар нет.
    pub max_spacing_ns: Option<i64>,
}

/// Результат [`GyroStreamIntegrator::inspect_coverage`]: вердикт покрытия и факты об отсчётах интервала.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverageInspection {
    /// Покрыт ли интервал (то же, что вернул бы `check_coverage`).
    pub verdict: Result<(), GyroUnavailable>,
    /// Факты об отсчётах интервала.
    pub window: GyroWindowStats,
}

impl CoverageInspection {
    /// Вердикт, вынесенный до просмотра отсчётов (нечисловой интервал, пустая лента): фактов нет.
    const fn without_samples(verdict: Result<(), GyroUnavailable>) -> Self {
        Self {
            verdict,
            window: GyroWindowStats {
                samples: 0,
                first_ns: None,
                last_ns: None,
                max_spacing_ns: None,
            },
        }
    }
}

/// Упорядоченная лента гироскопа для потокового интегрирования и контроля дыр.
#[derive(Debug, Clone)]
pub struct GyroStreamIntegrator {
    samples: VecDeque<DeviceGyroSample>,
    max_samples: usize,
}

impl Default for GyroStreamIntegrator {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_SAMPLES)
    }
}

impl GyroStreamIntegrator {
    /// Создаёт интегратор с ограниченной историей показаний.
    pub fn new(max_samples: usize) -> Self {
        let cap = max_samples.max(64);
        Self {
            samples: VecDeque::with_capacity(cap),
            max_samples: cap,
        }
    }

    /// Очищает накопленную ленту (при полном сбросе сессии).
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Возвращает число хранимых валидных показаний.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Проверяет, пуста ли лента.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Забирает показания из потокового кольца [`MotionRing`] за интервал `[from, to]`.
    pub fn ingest_from_ring(&mut self, ring: &MotionRing, from: BoottimeNanos, to: BoottimeNanos) {
        let batch = ring.samples_between(from, to);
        self.ingest_samples(&batch);
    }

    /// Добавляет срез показаний гироскопа (отбрасывает NaN/∞, держит строгий порядок времени).
    ///
    /// Дубликаты времени заменяют прежнее показание (как в `camera_motion::gyro::GyroTimeline`);
    /// показания с временем старше уже сохранённого хвоста вливаются через сортировку
    /// с удалением устаревших записей сверх `max_samples`.
    pub fn ingest_samples(&mut self, batch: &[GyroSample]) {
        if batch.is_empty() {
            return;
        }
        let mut needs_sort = false;
        let mut last_time = self.samples.back().map(|s| s.time_nanos);

        for sample in batch {
            let v = [
                f64::from(sample.velocity.x_rad_per_s),
                f64::from(sample.velocity.y_rad_per_s),
                f64::from(sample.velocity.z_rad_per_s),
            ];
            if !v.iter().all(|c| c.is_finite()) {
                continue;
            }
            let t = sample.time.as_nanos();
            let entry = DeviceGyroSample {
                time_nanos: t,
                velocity: v,
            };
            match last_time {
                None => {
                    self.samples.push_back(entry);
                    last_time = Some(t);
                }
                Some(prev) if t > prev => {
                    self.samples.push_back(entry);
                    last_time = Some(t);
                }
                Some(prev) if t == prev => {
                    if let Some(back) = self.samples.back_mut() {
                        *back = entry;
                    }
                }
                Some(_) => {
                    self.samples.push_back(entry);
                    needs_sort = true;
                }
            }
        }

        if needs_sort {
            let mut sorted: Vec<DeviceGyroSample> = self.samples.drain(..).collect();
            sorted.sort_by_key(|s| s.time_nanos);
            let mut dedup: Vec<DeviceGyroSample> = Vec::with_capacity(sorted.len());
            for s in sorted {
                match dedup.last_mut() {
                    Some(last) if last.time_nanos == s.time_nanos => *last = s,
                    _ => dedup.push(s),
                }
            }
            self.samples.extend(dedup);
        }

        while self.samples.len() > self.max_samples {
            self.samples.pop_front();
        }
    }

    /// Проверяет покрытие интервала `[from_nanos, to_nanos]` без дыр шире `max_gap`.
    /// Правила полностью согласованы с `camera_motion::gyro::GyroTimeline::check_coverage`.
    pub fn check_coverage(&self, from_nanos: f64, to_nanos: f64, max_gap: Duration) -> Result<(), GyroUnavailable> {
        self.inspect_coverage(from_nanos, to_nanos, max_gap).verdict
    }

    /// То же, что [`Self::check_coverage`], но вместе с вердиктом отдаёт факты об отсчётах интервала
    /// ([`GyroWindowStats`]). Факты собираются в тех же проходах по ленте, что и проверка: второго чтения
    /// ленты ради журнала нет (одно измерение — два потребителя). Вердикт и порядок проверок — те же, что у
    /// `check_coverage`: сначала нечисловой интервал, затем «нет показаний», затем дыра в начале, дыры
    /// внутри (первая по времени) и дыра в хвосте.
    pub fn inspect_coverage(&self, from_nanos: f64, to_nanos: f64, max_gap: Duration) -> CoverageInspection {
        if !(from_nanos.is_finite() && to_nanos.is_finite() && from_nanos <= to_nanos) {
            return CoverageInspection::without_samples(Err(GyroUnavailable::NonFiniteInterval));
        }
        let gap_nanos = i64::try_from(max_gap.as_nanos()).unwrap_or(i64::MAX);
        let gap = gap_nanos as f64;

        let (Some(first), Some(last)) = (self.samples.front(), self.samples.back()) else {
            return CoverageInspection::without_samples(Err(GyroUnavailable::NoSamples));
        };

        let slice = self.as_contiguous_slices();
        let any_near = slice
            .iter()
            .any(|s| (s.time_nanos as f64) >= from_nanos - gap && (s.time_nanos as f64) <= to_nanos + gap);
        let surrounds = (first.time_nanos as f64) <= from_nanos && (last.time_nanos as f64) >= to_nanos;

        // Один проход: отсчёты внутри интервала и наибольший промежуток между соседями, перекрывающими интервал.
        // Первая дыра внутри запоминается, но проход идёт до конца, чтобы факты были полными и при дыре.
        let mut window = GyroWindowStats::default();
        let mut first_inner_gap: Option<GyroUnavailable> = None;
        let mut prev: Option<DeviceGyroSample> = None;
        for curr in &slice {
            let time = curr.time_nanos as f64;
            if time >= from_nanos && time <= to_nanos {
                window.samples += 1;
                window.first_ns.get_or_insert(curr.time_nanos);
                window.last_ns = Some(curr.time_nanos);
            }
            if let Some(p) = prev {
                let overlaps = time > from_nanos && (p.time_nanos as f64) < to_nanos;
                if overlaps {
                    let spacing = curr.time_nanos.saturating_sub(p.time_nanos);
                    window.max_spacing_ns = Some(window.max_spacing_ns.map_or(spacing, |known| known.max(spacing)));
                    if spacing > gap_nanos && first_inner_gap.is_none() {
                        first_inner_gap = Some(gap_between(p.time_nanos as f64, time));
                    }
                }
            }
            prev = Some(*curr);
        }

        let verdict = if !any_near && !surrounds {
            Err(GyroUnavailable::NoSamples)
        } else if (first.time_nanos as f64) - from_nanos > gap {
            Err(gap_between(from_nanos, first.time_nanos as f64))
        } else if let Some(inner_gap) = first_inner_gap {
            Err(inner_gap)
        } else if to_nanos - (last.time_nanos as f64) > gap {
            Err(gap_between(last.time_nanos as f64, to_nanos))
        } else {
            Ok(())
        };
        CoverageInspection { verdict, window }
    }

    /// Поворот корпуса устройства между моментами `from_nanos` и `to_nanos` в осях устройства
    /// момента `from_nanos`: `R_dev(from)⁻¹ · R_dev(to)`.
    pub fn device_rotation_between(&self, from_nanos: f64, to_nanos: f64) -> UnitQuat {
        if !from_nanos.is_finite() || !to_nanos.is_finite() {
            return UnitQuat::IDENTITY;
        }
        if to_nanos < from_nanos {
            return self.device_rotation_between(to_nanos, from_nanos).inverse();
        }
        if (to_nanos - from_nanos).abs() <= 1e-6 || self.samples.is_empty() {
            return UnitQuat::IDENTITY;
        }

        let sorted = self.as_contiguous_slices();
        let first_inside = sorted.partition_point(|s| (s.time_nanos as f64) <= from_nanos);
        let after_last = sorted.partition_point(|s| (s.time_nanos as f64) < to_nanos);

        let mut rot = UnitQuat::IDENTITY;
        let mut step_start = from_nanos;
        let mut vel_start = velocity_at_slice(&sorted, from_nanos);

        for inside in &sorted[first_inside..after_last.max(first_inside)] {
            let step_end = inside.time_nanos as f64;
            rot = rot.then(step_rotation(step_start, step_end, vel_start, inside.velocity));
            step_start = step_end;
            vel_start = inside.velocity;
        }

        let vel_end = velocity_at_slice(&sorted, to_nanos);
        rot.then(step_rotation(step_start, to_nanos, vel_start, vel_end))
    }

    /// Поворот камеры между `from_nanos` и `to_nanos` в осях камеры момента `from_nanos`.
    /// Перевод между осями: `R_cam = A · R_dev · Aᵀ` (так как `v_cam = A · v_dev`).
    pub fn camera_rotation_between(&self, axes: &GyroAxes, from_nanos: f64, to_nanos: f64) -> UnitQuat {
        let q_dev = self.device_rotation_between(from_nanos, to_nanos);
        device_quat_to_camera(q_dev, axes)
    }

    /// Мгновенная угловая скорость корпуса в момент `time_nanos` (в осях устройства, рад/с).
    pub fn device_angular_velocity_at(&self, time_nanos: f64) -> Vec3 {
        if !time_nanos.is_finite() || self.samples.is_empty() {
            return [0.0; 3];
        }
        let sorted = self.as_contiguous_slices();
        velocity_at_slice(&sorted, time_nanos)
    }

    fn as_contiguous_slices(&self) -> Vec<DeviceGyroSample> {
        self.samples.iter().copied().collect()
    }
}

/// Переводит поворот из осей устройства в оси камеры: `M_cam = A · M_dev · Aᵀ`.
pub fn device_quat_to_camera(q_dev: UnitQuat, axes: &GyroAxes) -> UnitQuat {
    let a = axes.matrix();
    let a_t = mat3_transpose(&a);
    let m_cam = mat3_mul(&mat3_mul(&a, &q_dev.to_matrix()), &a_t);
    UnitQuat::from_matrix(&m_cam)
}

/// Переводит поворот из осей камеры в оси устройства: `M_dev = Aᵀ · M_cam · A`.
pub fn camera_quat_to_device(q_cam: UnitQuat, axes: &GyroAxes) -> UnitQuat {
    let a = axes.matrix();
    let a_t = mat3_transpose(&a);
    let m_dev = mat3_mul(&mat3_mul(&a_t, &q_cam.to_matrix()), &a);
    UnitQuat::from_matrix(&m_dev)
}

fn velocity_at_slice(samples: &[DeviceGyroSample], time_nanos: f64) -> Vec3 {
    let next = samples.partition_point(|s| (s.time_nanos as f64) <= time_nanos);
    match (next.checked_sub(1).map(|i| samples[i]), samples.get(next).copied()) {
        (Some(prev), Some(curr)) => {
            let span = (curr.time_nanos - prev.time_nanos) as f64;
            let w = if span > 0.0 {
                (time_nanos - prev.time_nanos as f64) / span
            } else {
                0.0
            };
            [
                prev.velocity[0] + w * (curr.velocity[0] - prev.velocity[0]),
                prev.velocity[1] + w * (curr.velocity[1] - prev.velocity[1]),
                prev.velocity[2] + w * (curr.velocity[2] - prev.velocity[2]),
            ]
        }
        (Some(only), None) | (None, Some(only)) => only.velocity,
        (None, None) => [0.0; 3],
    }
}

fn step_rotation(start_ns: f64, end_ns: f64, vel_start: Vec3, vel_end: Vec3) -> UnitQuat {
    let dt_s = (end_ns - start_ns) / NANOS_PER_SECOND;
    let avg = [
        0.5 * (vel_start[0] + vel_end[0]),
        0.5 * (vel_start[1] + vel_end[1]),
        0.5 * (vel_start[2] + vel_end[2]),
    ];
    UnitQuat::from_rotation_vector(vec_scale(avg, dt_s))
}

fn gap_between(from_nanos: f64, to_nanos: f64) -> GyroUnavailable {
    GyroUnavailable::Gap {
        missing_from: BoottimeNanos::from_nanos(from_nanos.round() as i64),
        missing_to: BoottimeNanos::from_nanos(to_nanos.round() as i64),
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::capture_result::SensorTimestamp;
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::ids::LensFacing;
    use camera_motion::{
        BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameTiming, FrameTimingParts, GyroConfig,
        OpticalStabilization, gyro,
    };
    use shell_contract::motion::AngularVelocity;

    use super::*;

    fn make_sample(t_ns: i64, wx: f32, wy: f32, wz: f32) -> GyroSample {
        GyroSample {
            time: BoottimeNanos::from_nanos(t_ns),
            velocity: AngularVelocity {
                x_rad_per_s: wx,
                y_rad_per_s: wy,
                z_rad_per_s: wz,
            },
        }
    }

    #[test]
    fn matches_camera_motion_gyro_predict_across_arbitrary_3d_motion() {
        let mut samples = Vec::new();
        for i in 0..100 {
            let t_ns = i * 2_500_000;
            let t_s = t_ns as f64 / 1e9;
            samples.push(make_sample(
                t_ns,
                (0.4 * (t_s * 7.0).sin()) as f32,
                (-0.7 + 0.3 * (t_s * 5.0).cos()) as f32,
                (0.5 * (t_s * 11.0).sin()) as f32,
            ));
        }

        let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
        let clock = ClockOffset::from_nanos(3_000_000);
        let geom = CameraGeometry::new(CameraGeometrySpec {
            focal_px: 2865.85,
            principal_point: BufferPoint::new(2040.3, 1515.4),
            gyro_axes: axes,
            stabilization: OpticalStabilization::Absent,
            clock_offset: clock,
        })
        .expect("геометрия");

        let ref_timing = FrameTiming::new(FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(40_000_000),
            exposure: Duration::from_millis(8),
            readout_skew: Duration::from_millis(16),
            rows: 3072,
        })
        .expect("ref timing");
        let tgt_timing = FrameTiming::new(FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(90_000_000),
            exposure: Duration::from_millis(8),
            readout_skew: Duration::from_millis(16),
            rows: 3072,
        })
        .expect("tgt timing");

        let config = GyroConfig {
            max_gap: Duration::from_millis(20),
            rolling_shutter_bands: 1,
        };
        let pred = match gyro::predict(&geom, &config, &ref_timing, &tgt_timing, &samples) {
            gyro::GyroPrediction::Ready(m) => m,
            other => panic!("ожидали Ready, получили {other:?}"),
        };

        let mut integrator = GyroStreamIntegrator::default();
        integrator.ingest_samples(&samples);
        let t_ref = ref_timing.center_mid_exposure_nanos(clock);
        let t_tgt = tgt_timing.center_mid_exposure_nanos(clock);
        integrator
            .check_coverage(t_ref, t_tgt, config.max_gap)
            .expect("покрытие");

        let q_ours = integrator.camera_rotation_between(&axes, t_ref, t_tgt);
        let q_ref = UnitQuat::from_rotation_vector(pred.rotation_at_center);
        assert!(
            q_ours.angular_distance(q_ref) < 1e-6,
            "расхождение с camera-motion: {} рад",
            q_ours.angular_distance(q_ref)
        );
    }

    #[test]
    fn axis_conjugation_roundtrips_and_detects_gaps() {
        let axes = GyroAxes::derived(SensorOrientation::Degrees270, LensFacing::Front);
        let q_dev = UnitQuat::from_rotation_vector([0.2, -0.5, 0.9]);
        let q_cam = device_quat_to_camera(q_dev, &axes);
        let q_back = camera_quat_to_device(q_cam, &axes);
        assert!(q_dev.angular_distance(q_back) < 1e-12);

        let mut integrator = GyroStreamIntegrator::default();
        integrator.ingest_samples(&[
            make_sample(10_000_000, 0.0, 0.0, 0.0),
            make_sample(50_000_000, 0.0, 0.0, 0.0),
        ]);
        let err = integrator.check_coverage(15_000_000.0, 45_000_000.0, Duration::from_millis(20));
        assert!(matches!(err, Err(GyroUnavailable::Gap { .. })));
    }

    #[test]
    fn inspection_gives_the_same_verdict_as_the_check_and_counts_the_samples_it_saw() {
        let gap = Duration::from_millis(20);
        let mut integrator = GyroStreamIntegrator::default();
        // Отсчёты каждые 5 мс на `0..100 мс` и дыра `100..160 мс`, затем снова каждые 5 мс до `200 мс`.
        let times_ms: Vec<i64> = (0..=20).map(|i| i * 5).chain((32..=40).map(|i| i * 5)).collect();
        let samples: Vec<GyroSample> = times_ms
            .iter()
            .map(|time_ms| make_sample(time_ms * 1_000_000, 0.0, 0.0, 0.0))
            .collect();
        integrator.ingest_samples(&samples);

        // Вердикты выписаны вручную по раскладке отсчётов, а не получены вызовом `check_coverage`.
        let hole = Err(GyroUnavailable::Gap {
            missing_from: BoottimeNanos::from_nanos(100_000_000),
            missing_to: BoottimeNanos::from_nanos(160_000_000),
        });
        let expected: [((f64, f64), Result<(), GyroUnavailable>); 5] = [
            ((20.0, 60.0), Ok(())),   // внутри плотного начала
            ((90.0, 120.0), hole),    // дыра пересекает интервал справа
            ((110.0, 150.0), hole),   // интервал целиком внутри дыры
            ((170.0, 190.0), Ok(())), // внутри плотного конца
            ((150.0, 400.0), hole),   // первая дыра по времени важнее хвоста за последним отсчётом
        ];
        for ((from_ms, to_ms), verdict) in expected {
            let inspection = integrator.inspect_coverage(from_ms * 1e6, to_ms * 1e6, gap);
            assert_eq!(inspection.verdict, verdict, "интервал {from_ms}..{to_ms} мс");
            // Тонкая обёртка обязана отдавать тот же вердикт.
            assert_eq!(integrator.check_coverage(from_ms * 1e6, to_ms * 1e6, gap), verdict);
        }

        // Интервал целиком внутри плотного участка: 9 отсчётов (20..=60 мс), промежуток ровно 5 мс.
        let dense = integrator.inspect_coverage(20e6, 60e6, gap);
        assert_eq!(dense.verdict, Ok(()));
        assert_eq!(dense.window.samples, 9);
        assert_eq!(dense.window.first_ns, Some(20_000_000));
        assert_eq!(dense.window.last_ns, Some(60_000_000));
        assert_eq!(dense.window.max_spacing_ns, Some(5_000_000));

        // Интервал через дыру: вердикт — дыра с её границами, а наибольший промежуток — сама дыра `100..160 мс`.
        let across = integrator.inspect_coverage(90e6, 170e6, gap);
        assert_eq!(
            across.verdict,
            Err(GyroUnavailable::Gap {
                missing_from: BoottimeNanos::from_nanos(100_000_000),
                missing_to: BoottimeNanos::from_nanos(160_000_000),
            })
        );
        assert_eq!(across.window.max_spacing_ns, Some(60_000_000));
        // Внутри `[90, 170]` лежат отсчёты 90, 95, 100 и 160, 165, 170 мс.
        assert_eq!(across.window.samples, 6);
    }

    #[test]
    fn inspection_of_nonsense_intervals_has_no_facts() {
        let mut integrator = GyroStreamIntegrator::default();
        let gap = Duration::from_millis(20);
        let silent = integrator.inspect_coverage(0.0, 10e6, gap);
        assert_eq!(silent.verdict, Err(GyroUnavailable::NoSamples));
        assert_eq!(silent.window, GyroWindowStats::default());

        integrator.ingest_samples(&[make_sample(0, 0.0, 0.0, 0.0), make_sample(5_000_000, 0.0, 0.0, 0.0)]);
        let inverted = integrator.inspect_coverage(10e6, 0.0, gap);
        assert_eq!(inverted.verdict, Err(GyroUnavailable::NonFiniteInterval));
        assert_eq!(inverted.window, GyroWindowStats::default());
    }

    /// Прежняя реализация проверки покрытия (до объединения с подсчётом фактов), по времени отсчётов.
    fn reference_coverage(
        times_ns: &[i64],
        from_nanos: f64,
        to_nanos: f64,
        max_gap: Duration,
    ) -> Result<(), GyroUnavailable> {
        if !(from_nanos.is_finite() && to_nanos.is_finite() && from_nanos <= to_nanos) {
            return Err(GyroUnavailable::NonFiniteInterval);
        }
        let gap_nanos = i64::try_from(max_gap.as_nanos()).unwrap_or(i64::MAX);
        let gap = gap_nanos as f64;
        let (Some(first), Some(last)) = (times_ns.first(), times_ns.last()) else {
            return Err(GyroUnavailable::NoSamples);
        };
        let any_near = times_ns
            .iter()
            .any(|&t| (t as f64) >= from_nanos - gap && (t as f64) <= to_nanos + gap);
        let surrounds = (*first as f64) <= from_nanos && (*last as f64) >= to_nanos;
        if !any_near && !surrounds {
            return Err(GyroUnavailable::NoSamples);
        }
        if (*first as f64) - from_nanos > gap {
            return Err(gap_between(from_nanos, *first as f64));
        }
        for pair in times_ns.windows(2) {
            let overlaps = (pair[1] as f64) > from_nanos && (pair[0] as f64) < to_nanos;
            if overlaps && pair[1].saturating_sub(pair[0]) > gap_nanos {
                return Err(gap_between(pair[0] as f64, pair[1] as f64));
            }
        }
        if to_nanos - (*last as f64) > gap {
            return Err(gap_between(*last as f64, to_nanos));
        }
        Ok(())
    }

    #[test]
    fn inspection_verdict_matches_the_previous_check_on_many_random_layouts() {
        // Простой детерминированный генератор: воспроизводимость важнее качества случайности.
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let max_gap = Duration::from_millis(20);
        for _ in 0..2_000 {
            // Лента: 0–40 отсчётов с шагом 1–30 мс, начиная с 0–50 мс.
            let count = next(41);
            let mut time_ms = next(51) as i64;
            let mut times_ns = Vec::new();
            for _ in 0..count {
                times_ns.push(time_ms * 1_000_000);
                time_ms += 1 + next(30) as i64;
            }
            let samples: Vec<GyroSample> = times_ns.iter().map(|&t| make_sample(t, 0.0, 0.0, 0.0)).collect();
            let mut integrator = GyroStreamIntegrator::default();
            integrator.ingest_samples(&samples);

            let from_ns = next(900) as f64 * 1e6 / 2.0;
            let to_ns = from_ns + next(400) as f64 * 1e6 / 2.0;
            let inspection = integrator.inspect_coverage(from_ns, to_ns, max_gap);
            assert_eq!(
                inspection.verdict,
                reference_coverage(&times_ns, from_ns, to_ns, max_gap),
                "лента {times_ns:?}, интервал {from_ns}..{to_ns}"
            );
            // Факты согласованы с лентой: отсчёты внутри интервала посчитаны независимо.
            let inside: Vec<i64> = times_ns
                .iter()
                .copied()
                .filter(|&t| (t as f64) >= from_ns && (t as f64) <= to_ns)
                .collect();
            assert_eq!(inspection.window.samples as usize, inside.len());
            assert_eq!(inspection.window.first_ns, inside.first().copied());
            assert_eq!(inspection.window.last_ns, inside.last().copied());
        }
    }
}
