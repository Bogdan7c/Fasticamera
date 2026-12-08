//! Скользящий планировщик траектории с `look-ahead` окном (`4–6` кадров ≈ 70–100 мс).
//!
//! Ключевые свойства:
//! * Вся траектория ведётся в **угловом пространстве `SO(3)` (в радианах, в осях устройства)**,
//!   поэтому при переключении объектива (`wide ↔ ultrawide` или смене фокусного/кропа)
//!   не возникает скачков в пикселях.
//! * Нулевофазовое сглаживание по симметричному окну с **неотрицательными весами** через
//!   риманово среднее [`UnitQuat::geodesic_mean`]:
//!   1. Панорама начинается плавно за несколько кадров до движения (без запаздывания);
//!   2. Резкая остановка после разворота на 90° **математически не даёт перехлёста (overshoot)**,
//!      так как сглаженная поза всегда лежит в выпуклой оболочке окна.
//! * Кривая реакции на панораму [`PanResponseCurve`] (`A1`):
//!   - [`PanResponseCurve::AdaptiveRelease`] (по умолчанию) при угловой скорости выше
//!     порога (~28°/с) плавно сужает окно сглаживания, позволяя камере естественно следовать
//!     за быстрой проводкой без «резины» и лишнего расхода кропа;
//!   - [`PanResponseCurve::LockedHold`] сохраняет полную жёсткость окна даже на резких поворотах.

use std::collections::VecDeque;

use video_contract::{PanResponseCurve, StabilizationMode, StabilizationSettings};

use crate::rotation::{UnitQuat, vec_norm};

/// Максимальное число прошлых поз, сохраняемое для симметричного окна.
const MAX_PAST_HISTORY: usize = 32;

/// Порог угловой скорости (~28°/с), выше которого включается мягкое отпускание в `AdaptiveRelease`.
const PAN_RELEASE_START_RAD_S: f64 = 0.48;
/// Скорость полного следования в `AdaptiveRelease` (~115°/с).
const PAN_RELEASE_FULL_RAD_S: f64 = 2.00;

/// Лёгкая запись прошлой позы без пользовательской нагрузки.
#[derive(Debug, Clone, Copy)]
struct PastPoseSample {
    raw_device_pose: UnitQuat,
    angular_speed_rad_s: f64,
}

/// Запись одного кадра в очереди `look-ahead`.
#[derive(Debug, Clone)]
struct PendingTrajectoryNode<T> {
    payload: T,
    raw_device_pose: UnitQuat,
    angular_speed_rad_s: f64,
}

/// Результат планирования для одного готового кадра.
#[derive(Debug, Clone)]
pub struct PlannedFramePose<T> {
    /// Исходная нагрузка кадра (в строгом порядке FIFO).
    pub payload: T,
    /// Фактическая поза корпуса в момент центра кадра.
    pub raw_device_pose: UnitQuat,
    /// Сглаженная виртуальная поза корпуса (без учёта крена горизонта — крен добавляется далее).
    pub smoothed_device_pose: UnitQuat,
    /// Поправка стабилизатора «реальная поза относительно виртуальной» в осях устройства:
    /// `Δq_dev = q_smooth⁻¹ · q_raw`.
    pub device_stabilization_delta: UnitQuat,
    /// Измеренная локальная скорость движения вокруг этого кадра, рад/с.
    pub local_speed_rad_s: f64,
}

/// Потоковый планировщик траектории со скользящим `look-ahead` буфером.
#[derive(Debug, Clone)]
pub struct LookAheadPlanner<T> {
    past: VecDeque<PastPoseSample>,
    pending: VecDeque<PendingTrajectoryNode<T>>,
    current_pose: UnitQuat,
    last_time_ns: Option<i64>,
}

impl<T> Default for LookAheadPlanner<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> LookAheadPlanner<T> {
    /// Создаёт пустой планировщик с начальной позой `IDENTITY`.
    pub fn new() -> Self {
        Self {
            past: VecDeque::with_capacity(MAX_PAST_HISTORY),
            pending: VecDeque::with_capacity(16),
            current_pose: UnitQuat::IDENTITY,
            last_time_ns: None,
        }
    }

    /// Сбрасывает все очереди и накопленную позу.
    pub fn reset(&mut self) {
        self.past.clear();
        self.pending.clear();
        self.current_pose = UnitQuat::IDENTITY;
        self.last_time_ns = None;
    }

    /// Число кадров, ожидающих в окне `look-ahead`.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Последняя известная сырая поза устройства.
    pub const fn current_pose(&self) -> UnitQuat {
        self.current_pose
    }

    /// Добавляет новый кадр по угловому приращению `delta_device_from_prev` (в осях устройства)
    /// и, если буфер `look-ahead` заполнен, возвращает сглаженную позу самого старого кадра в окне.
    pub fn push_and_pop_ready(
        &mut self,
        payload: T,
        center_time_ns: i64,
        delta_device_from_prev: UnitQuat,
        look_ahead_frames: usize,
        settings: StabilizationSettings,
    ) -> Option<PlannedFramePose<T>> {
        let dt_s = self
            .last_time_ns
            .map(|prev| ((center_time_ns - prev) as f64 / 1e9).clamp(1e-4, 0.25))
            .unwrap_or(1.0 / 60.0);
        self.last_time_ns = Some(center_time_ns);

        let rot_vec = delta_device_from_prev.to_rotation_vector();
        let angular_speed_rad_s = vec_norm(rot_vec) / dt_s;
        self.current_pose = self.current_pose.then(delta_device_from_prev);

        self.pending.push_back(PendingTrajectoryNode {
            payload,
            raw_device_pose: self.current_pose,
            angular_speed_rad_s,
        });

        if self.pending.len() <= look_ahead_frames {
            return None;
        }
        self.pop_smoothed_front(settings)
    }

    /// Честно довыдаёт весь остаток очереди `look-ahead` при остановке записи (`flush`).
    pub fn flush(&mut self, settings: StabilizationSettings) -> Vec<PlannedFramePose<T>> {
        let mut drained = Vec::with_capacity(self.pending.len());
        while let Some(frame) = self.pop_smoothed_front(settings) {
            drained.push(frame);
        }
        drained
    }

    fn pop_smoothed_front(&mut self, settings: StabilizationSettings) -> Option<PlannedFramePose<T>> {
        let future_count = self.pending.len().checked_sub(1)?;
        let past_count = self.past.len();

        let smoothed = match settings.mode {
            StabilizationMode::Off => self.pending.front()?.raw_device_pose,
            StabilizationMode::Standard | StabilizationMode::Action | StabilizationMode::Horizon => {
                // Симметричное окно радиуса `half_span` по доступным прошлым и будущим кадрам:
                // в начале и конце клипа (`flush`) окно сужается симметрично, сохраняя нулевую фазу.
                let base_radius = compute_filter_radius(settings);
                let target_speed = local_pan_speed(&self.past, &self.pending);
                let effective_radius = adapt_radius_for_pan(base_radius, target_speed, settings);

                let desired_half = effective_radius.ceil() as usize;
                let half_span = if future_count > 0 && past_count > 0 {
                    past_count.min(future_count).min(desired_half).max(1)
                } else {
                    0
                };

                if half_span == 0 {
                    self.pending.front()?.raw_device_pose
                } else {
                    let sigma = (effective_radius * 0.90).max(0.85);
                    let mut weighted: Vec<(UnitQuat, f64)> = Vec::with_capacity(2 * half_span + 1);

                    // Прошлые кадры: от `-half_span` до `-1`.
                    let past_start = past_count - half_span;
                    for (offset_idx, node) in self.past.iter().skip(past_start).enumerate() {
                        let dist = (half_span - offset_idx) as f64;
                        weighted.push((node.raw_device_pose, gaussian_weight(dist, sigma)));
                    }

                    // Центральный кадр (`0`) и будущие кадры (`+1..=+half_span`).
                    for (idx, node) in self.pending.iter().take(half_span + 1).enumerate() {
                        let dist = idx as f64;
                        weighted.push((node.raw_device_pose, gaussian_weight(dist, sigma)));
                    }

                    UnitQuat::geodesic_mean(weighted.iter().copied())
                }
            }
        };

        let target = self.pending.pop_front()?;
        // Поправка стабилизатора «реальная поза -> сглаженная виртуальная поза»:
        // d_world = R_raw · (R_raw⁻¹ · R_smooth) · d_virt = R_smooth · d_virt.
        let delta = target.raw_device_pose.inverse().then(smoothed);
        self.push_past_sample(PastPoseSample {
            raw_device_pose: target.raw_device_pose,
            angular_speed_rad_s: target.angular_speed_rad_s,
        });

        Some(PlannedFramePose {
            payload: target.payload,
            raw_device_pose: target.raw_device_pose,
            smoothed_device_pose: smoothed,
            device_stabilization_delta: delta,
            local_speed_rad_s: target.angular_speed_rad_s,
        })
    }

    fn push_past_sample(&mut self, sample: PastPoseSample) {
        if self.past.len() >= MAX_PAST_HISTORY {
            self.past.pop_front();
        }
        self.past.push_back(sample);
    }
}

/// Базовый радиус окна сглаживания (в кадрах) по режиму и ползунку чувствительности `0..=100`.
fn compute_filter_radius(settings: StabilizationSettings) -> f64 {
    let sens = f64::from(settings.sensitivity.value()) / 100.0;
    match settings.mode {
        StabilizationMode::Off => 0.0,
        StabilizationMode::Standard => 1.5 + 3.0 * sens,
        StabilizationMode::Action | StabilizationMode::Horizon => 2.5 + 3.5 * sens,
    }
}

/// Оценивает среднюю локальную угловую скорость вокруг целевого кадра (по прошлому и будущему).
fn local_pan_speed<T>(past: &VecDeque<PastPoseSample>, pending: &VecDeque<PendingTrajectoryNode<T>>) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for p in past.iter().rev().take(2) {
        sum += p.angular_speed_rad_s;
        count += 1;
    }
    for f in pending.iter().take(3) {
        sum += f.angular_speed_rad_s;
        count += 1;
    }
    if count == 0 { 0.0 } else { sum / (count as f64) }
}

/// Применяет политику [`PanResponseCurve`] (`A1`) к ширине сглаживающего ядра.
fn adapt_radius_for_pan(base_radius: f64, speed_rad_s: f64, settings: StabilizationSettings) -> f64 {
    match settings.pan_response {
        PanResponseCurve::LockedHold => base_radius,
        PanResponseCurve::AdaptiveRelease => {
            if speed_rad_s <= PAN_RELEASE_START_RAD_S {
                return base_radius;
            }
            let t = ((speed_rad_s - PAN_RELEASE_START_RAD_S) / (PAN_RELEASE_FULL_RAD_S - PAN_RELEASE_START_RAD_S))
                .clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            // При быстрой панораме уменьшаем окно вплоть до ~1.1 кадра, чтобы идти за рукой без отката.
            let min_radius = 1.1;
            base_radius + (min_radius - base_radius) * smooth
        }
    }
}

fn gaussian_weight(distance: f64, sigma: f64) -> f64 {
    (-0.5 * (distance / sigma).powi(2)).exp()
}

#[cfg(test)]
mod tests {
    use video_contract::StabilizationSensitivity;

    use super::*;

    fn settings(mode: StabilizationMode, sensitivity: u8, pan_response: PanResponseCurve) -> StabilizationSettings {
        StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(sensitivity).expect("sens"),
            pan_response,
        }
    }

    #[test]
    fn sharp_90_deg_turn_and_stop_has_zero_overshoot_and_flush_drains_all() {
        let mut planner = LookAheadPlanner::<usize>::new();
        let cfg = settings(StabilizationMode::Action, 85, PanResponseCurve::LockedHold);
        let look_ahead = 5usize;
        let dt_ns = 16_666_667_i64;
        let step_90 = std::f64::consts::FRAC_PI_2 / 12.0;

        let mut outputs = Vec::new();
        for frame_id in 0..45 {
            // Кадры 0..9: покой; 10..21: резкий поворот на 90°; 22..44: жёсткий стоп.
            let dy = if (10..22).contains(&frame_id) { step_90 } else { 0.0 };
            let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], dy);
            if let Some(ready) = planner.push_and_pop_ready(frame_id, frame_id as i64 * dt_ns, delta, look_ahead, cfg) {
                outputs.push(ready);
            }
        }
        assert_eq!(planner.pending_len(), look_ahead);
        outputs.extend(planner.flush(cfg));
        assert_eq!(outputs.len(), 45);
        assert_eq!(planner.pending_len(), 0);

        // Проверяем строгий порядок FIFO и отсутствие перехлёста за 90° (π/2).
        for (idx, out) in outputs.iter().enumerate() {
            assert_eq!(out.payload, idx);
            let yaw = out.smoothed_device_pose.to_rotation_vector()[1];
            assert!(
                (-1e-9..=std::f64::consts::FRAC_PI_2 + 1e-9).contains(&yaw),
                "перехлёст на кадре {idx}: yaw = {}°",
                yaw.to_degrees()
            );
        }
    }

    #[test]
    fn adaptive_release_follows_fast_pan_closer_than_locked_hold() {
        let mut adaptive = LookAheadPlanner::<usize>::new();
        let mut locked = LookAheadPlanner::<usize>::new();
        let s_adapt = settings(StabilizationMode::Action, 90, PanResponseCurve::AdaptiveRelease);
        let s_lock = settings(StabilizationMode::Action, 90, PanResponseCurve::LockedHold);
        let dt_ns = 16_666_667_i64;

        let mut err_adapt = 0.0_f64;
        let mut err_lock = 0.0_f64;

        for i in 0..25 {
            // Быстрая панорама 90°/с (~0.026 рад/кадр при 60 fps).
            let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], 0.026);
            if let Some(a) = adaptive.push_and_pop_ready(i, i as i64 * dt_ns, delta, 5, s_adapt) {
                err_adapt = err_adapt.max(a.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY));
            }
            if let Some(l) = locked.push_and_pop_ready(i, i as i64 * dt_ns, delta, 5, s_lock) {
                err_lock = err_lock.max(l.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY));
            }
        }

        // Проверяем также на неравномерной ускоряющейся проводке, где ширина ядра меняет отставание.
        let mut a2 = LookAheadPlanner::<usize>::new();
        let mut l2 = LookAheadPlanner::<usize>::new();
        let mut max_lag_adapt = 0.0_f64;
        let mut max_lag_lock = 0.0_f64;
        for i in 0..30 {
            let speed_step = if (8..20).contains(&i) { 0.032 } else { 0.0 };
            let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], speed_step);
            if let Some(a) = a2.push_and_pop_ready(i, i as i64 * dt_ns, delta, 5, s_adapt) {
                max_lag_adapt = max_lag_adapt.max(a.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY));
            }
            if let Some(l) = l2.push_and_pop_ready(i, i as i64 * dt_ns, delta, 5, s_lock) {
                max_lag_lock = max_lag_lock.max(l.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY));
            }
        }
        assert!(
            max_lag_adapt < max_lag_lock,
            "AdaptiveRelease ({max_lag_adapt:.4}) должен отпускать быстрее LockedHold ({max_lag_lock:.4})"
        );
    }

    #[test]
    fn stabilization_delta_cancels_raw_shake_back_to_smoothed_pose() {
        let mut planner = LookAheadPlanner::<usize>::new();
        let cfg = settings(StabilizationMode::Action, 90, PanResponseCurve::LockedHold);
        let dt_ns = 16_666_667_i64;
        // Импульс +2° и возврат обратно.
        let angles = [0.0, 0.0, 2.0_f64.to_radians(), -2.0_f64.to_radians(), 0.0, 0.0];
        let mut prev = UnitQuat::IDENTITY;
        let mut out = Vec::new();
        for (idx, a) in angles.iter().enumerate() {
            let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], *a);
            prev = prev.then(delta);
            if let Some(p) = planner.push_and_pop_ready(idx, (idx as i64) * dt_ns, delta, 2, cfg) {
                out.push(p);
            }
        }
        out.extend(planner.flush(cfg));
        for p in &out {
            let reconstructed = p.raw_device_pose.then(p.device_stabilization_delta);
            assert!(
                reconstructed.angular_distance(p.smoothed_device_pose) < 1e-10,
                "R_raw · ΔR_stab обязан равняться R_smooth"
            );
        }
    }
}
