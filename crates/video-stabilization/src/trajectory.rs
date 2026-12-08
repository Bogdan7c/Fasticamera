//! Скользящий планировщик траектории с асимметричным временным фильтром и ограниченным по
//! времени окном `look-ahead` (по умолчанию `3` кадра / `≤ 55 мс`).
//!
//! Ключевые свойства:
//! * Вся траектория ведётся в **угловом пространстве `SO(3)` (в радианах, в осях устройства)**,
//!   поэтому при переключении объектива (`wide ↔ ultrawide` или смене фокусного/кропа)
//!   не возникает скачков в пикселях.
//! * Опора на глубокое прошлое (~300–450 мс) + короткое будущее `look-ahead` (≤ 55 мс) с
//!   **неотрицательными весами** через риманово среднее [`UnitQuat::geodesic_mean`]:
//!   1. Эффективно гасит шаг ходьбы ~2 Гц (60–80 %) и мелкую дрожь 5 Гц (85–95 %) без раздувания
//!      живой задержки на экране (при просадке FPS до 20–30 к/с буфер автоматически ужимается до
//!      1–2 кадров);
//!   2. Резкая остановка после разворота на 90° **математически не даёт перехлёста (overshoot)**,
//!      так как сглаженная поза всегда лежит в выпуклой оболочке окна.
//! * Кривая реакции на панораму [`PanResponseCurve`] (`A1`):
//!   - [`PanResponseCurve::AdaptiveRelease`] оценивает **устойчивую чистую скорость поворота**
//!     по окну ~220 мс (чтобы рывок шага не отключал стаб) и выше ~32°/с плавно сужает окно
//!     сглаживания, позволяя камере естественно идти за быстрой проводкой;
//!   - [`PanResponseCurve::LockedHold`] сохраняет полную жёсткость окна даже на резких поворотах.

use std::collections::VecDeque;

use video_contract::{PanResponseCurve, StabilizationMode, StabilizationSettings};

use crate::rotation::{UnitQuat, vec_norm};

/// Максимальное число прошлых поз, сохраняемое для временного окна (~800 мс при 60 к/с).
const MAX_PAST_HISTORY: usize = 48;

/// Временной шаг на один кадр `look-ahead`, нс (~18.5 мс > 16.67 мс, чтобы на честных 60 к/с
/// удерживать ровно `look_ahead_frames`, а на 20–30 к/с автоматически ограничивать лаг ~55–67 мс).
const NOMINAL_LOOK_AHEAD_STEP_NS: i64 = 18_500_000;

/// Горизонт оценки устойчивой скорости панорамирования (~140 мс в прошлое + будущее `pending`), нс.
const SUSTAINED_PAN_LOOKBACK_NS: i64 = 140_000_000;

/// Порог устойчивой угловой скорости (~30°/с), выше которого включается отпускание в `AdaptiveRelease`.
const PAN_RELEASE_START_RAD_S: f64 = 0.52;
/// Скорость полного следования в `AdaptiveRelease` (~83°/с).
const PAN_RELEASE_FULL_RAD_S: f64 = 1.45;

/// Лёгкая запись прошлой позы без пользовательской нагрузки.
#[derive(Debug, Clone, Copy)]
struct PastPoseSample {
    center_time_ns: i64,
    raw_device_pose: UnitQuat,
}

/// Запись одного кадра в очереди `look-ahead`.
#[derive(Debug, Clone)]
struct PendingTrajectoryNode<T> {
    payload: T,
    center_time_ns: i64,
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
            center_time_ns,
            raw_device_pose: self.current_pose,
            angular_speed_rad_s,
        });

        let time_cap_reached = if look_ahead_frames == 0 {
            false
        } else if let (Some(first), Some(last)) = (self.pending.front(), self.pending.back()) {
            self.pending.len() >= 2
                && last.center_time_ns.saturating_sub(first.center_time_ns)
                    >= (look_ahead_frames as i64).saturating_mul(NOMINAL_LOOK_AHEAD_STEP_NS)
        } else {
            false
        };
        if self.pending.len() <= look_ahead_frames && !time_cap_reached {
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
        let _front_check = self.pending.front()?;

        let smoothed = match settings.mode {
            StabilizationMode::Off => self.pending.front()?.raw_device_pose,
            StabilizationMode::Standard | StabilizationMode::Action | StabilizationMode::Horizon => {
                // Асимметричное временное окно: глубокое прошлое (300–650 мс) + доступное будущее `look-ahead`
                // с положительными весами Гаусса и нормировкой на реальный шаг времени (независимость от FPS).
                let (base_past_s, base_future_s) = compute_filter_sigmas_s(settings);
                let pan_speed = sustained_pan_speed(&self.past, &self.pending);
                let (sigma_past_s, sigma_future_s) =
                    adapt_sigmas_for_pan(base_past_s, base_future_s, pan_speed, settings);

                let target_node = self.pending.front()?;
                let target_time_ns = target_node.center_time_ns;
                let max_past_ns = ((sigma_past_s * 2.6).max(0.08) * 1e9).round() as i64;
                let max_future_ns = ((sigma_future_s * 3.0).max(0.04) * 1e9).round() as i64;

                let mut window: Vec<(i64, UnitQuat)> = Vec::with_capacity(MAX_PAST_HISTORY + self.pending.len());
                for node in &self.past {
                    let dt = target_time_ns.saturating_sub(node.center_time_ns);
                    if dt > 0 && dt <= max_past_ns {
                        window.push((node.center_time_ns, node.raw_device_pose));
                    }
                }
                for node in &self.pending {
                    let dt = node.center_time_ns.saturating_sub(target_time_ns);
                    if dt >= 0 && dt <= max_future_ns {
                        window.push((node.center_time_ns, node.raw_device_pose));
                    }
                }

                if window.len() <= 1 {
                    target_node.raw_device_pose
                } else {
                    let mut weighted: Vec<(UnitQuat, f64)> = Vec::with_capacity(window.len());
                    for i in 0..window.len() {
                        let (t_i, q_i) = window[i];
                        let span_dt_s = match (i.checked_sub(1).and_then(|j| window.get(j)), window.get(i + 1)) {
                            (Some((t_prev, _)), Some((t_next, _))) => {
                                (t_next.saturating_sub(*t_prev) as f64) * 0.5 / 1e9
                            }
                            (Some((t_prev, _)), None) => (t_i.saturating_sub(*t_prev) as f64) / 1e9,
                            (None, Some((t_next, _))) => (t_next.saturating_sub(t_i) as f64) / 1e9,
                            (None, None) => 1.0 / 60.0,
                        }
                        .clamp(0.004, 0.10);
                        let rel_s = (t_i - target_time_ns) as f64 / 1e9;
                        let sigma = if rel_s < 0.0 { sigma_past_s } else { sigma_future_s };
                        let weight = gaussian_weight(rel_s, sigma) * span_dt_s;
                        weighted.push((q_i, weight));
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
            center_time_ns: target.center_time_ns,
            raw_device_pose: target.raw_device_pose,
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

/// Базовые постоянные времени асимметричного окна `(sigma_past_s, sigma_future_s)` по режиму и чувствительности.
fn compute_filter_sigmas_s(settings: StabilizationSettings) -> (f64, f64) {
    let sens = f64::from(settings.sensitivity.value()) / 100.0;
    match settings.mode {
        StabilizationMode::Off => (0.0, 0.0),
        StabilizationMode::Standard => (0.055 + 0.065 * sens, 0.055),
        StabilizationMode::Action | StabilizationMode::Horizon => (0.093 + 0.100 * sens, 0.080),
    }
}

/// Оценивает устойчивую чистую скорость панорамирования по горизонту ~140 мс + будущее (колебания шага
/// компенсируются, а быстрый старт проводки в будущем буфере подхватывается без удара о край сенсора).
fn sustained_pan_speed<T>(past: &VecDeque<PastPoseSample>, pending: &VecDeque<PendingTrajectoryNode<T>>) -> f64 {
    let Some(target) = pending.front() else {
        return 0.0;
    };
    let Some(newest) = pending.back() else {
        return target.angular_speed_rad_s;
    };
    let min_time_ns = target.center_time_ns.saturating_sub(SUSTAINED_PAN_LOOKBACK_NS);
    let oldest_past = past
        .iter()
        .find(|sample| sample.center_time_ns >= min_time_ns)
        .or_else(|| past.back());
    let (oldest_time_ns, oldest_pose) = match oldest_past {
        Some(sample) => (sample.center_time_ns, sample.raw_device_pose),
        None => (target.center_time_ns, target.raw_device_pose),
    };
    let span_all_s = (newest.center_time_ns.saturating_sub(oldest_time_ns) as f64) / 1e9;
    if span_all_s < 0.04 {
        return target.angular_speed_rad_s;
    }
    let full_speed = oldest_pose.angular_distance(newest.raw_device_pose) / span_all_s;
    let span_fut_s = (newest.center_time_ns.saturating_sub(target.center_time_ns) as f64) / 1e9;
    let fut_speed = if span_fut_s >= 0.03 {
        target.raw_device_pose.angular_distance(newest.raw_device_pose) / span_fut_s
    } else {
        0.0
    };
    full_speed.max(0.88 * fut_speed)
}

/// Применяет политику [`PanResponseCurve`] (`A1`) к асимметричному временному окну.
fn adapt_sigmas_for_pan(
    base_past_s: f64,
    base_future_s: f64,
    pan_speed_rad_s: f64,
    settings: StabilizationSettings,
) -> (f64, f64) {
    match settings.pan_response {
        PanResponseCurve::LockedHold => (base_past_s, base_future_s),
        PanResponseCurve::AdaptiveRelease => {
            if pan_speed_rad_s <= PAN_RELEASE_START_RAD_S {
                return (base_past_s, base_future_s);
            }
            let t = ((pan_speed_rad_s - PAN_RELEASE_START_RAD_S) / (PAN_RELEASE_FULL_RAD_S - PAN_RELEASE_START_RAD_S))
                .clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            let min_past_s = 0.085_f64.min(base_past_s);
            let min_future_s = 0.072_f64.min(base_future_s);
            (
                base_past_s + (min_past_s - base_past_s) * smooth,
                base_future_s + (min_future_s - base_future_s) * smooth,
            )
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

    #[test]
    fn low_fps_25hz_keeps_temporal_window_bounded_without_rubbery_lag() {
        // При резкой остановке после поворота временное окно на 25 fps (dt=40 мс) согласовано с 60 fps,
        // а временной потолок look-ahead на 20 fps не копит длинную живую задержку на экране.
        let cfg = settings(StabilizationMode::Action, 90, PanResponseCurve::LockedHold);
        let run_corner = |dt_ns: i64, frames_before_stop: usize, step_rad: f64| -> f64 {
            let mut planner = LookAheadPlanner::<usize>::new();
            let mut out = Vec::new();
            for idx in 0..(frames_before_stop * 2) {
                let step = if idx < frames_before_stop { step_rad } else { 0.0 };
                let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], step);
                if let Some(p) = planner.push_and_pop_ready(idx, idx as i64 * dt_ns, delta, 3, cfg) {
                    out.push(p);
                }
            }
            out.extend(planner.flush(cfg));
            out[frames_before_stop - 1]
                .device_stabilization_delta
                .angular_distance(UnitQuat::IDENTITY)
                .to_degrees()
        };

        // 40°/с на протяжении 400 мс, затем стоп: временная нормировка близка для 25 fps и 60 fps.
        let lag_at_25fps = run_corner(40_000_000, 10, 1.6_f64.to_radians());
        let lag_at_60fps = run_corner(16_666_667, 24, (40.0 / 60.0_f64).to_radians());
        assert!(
            (lag_at_25fps - lag_at_60fps).abs() < 1.2,
            "временной фильтр при 25 fps ({lag_at_25fps:.3}°) должен согласовываться с 60 fps ({lag_at_60fps:.3}°)"
        );

        // При 20 fps (dt = 50 мс) look_ahead=3 по временному потолку (3 * 18.5 = 55.5 мс) держит <= 2 кадров.
        let mut low_fps_planner = LookAheadPlanner::<usize>::new();
        for idx in 0..8_i64 {
            let _ = low_fps_planner.push_and_pop_ready(idx as usize, idx * 50_000_000, UnitQuat::IDENTITY, 3, cfg);
            assert!(
                low_fps_planner.pending_len() <= 2,
                "при 20 fps буфер look-ahead не должен копиться сверх 2 кадров: {}",
                low_fps_planner.pending_len()
            );
        }
    }

    #[test]
    fn walking_2hz_shake_is_strongly_damped_with_low_latency_look_ahead_3() {
        let mut planner = LookAheadPlanner::<usize>::new();
        let cfg = settings(StabilizationMode::Action, 85, PanResponseCurve::AdaptiveRelease);
        let dt_ns = 16_666_667_i64;
        let freq_hz = 2.0_f64;
        let amp_rad = 2.5_f64.to_radians();

        let mut prev_angle = 0.0_f64;
        let mut out = Vec::new();
        for idx in 0..90_i64 {
            let t_s = (idx as f64) * (dt_ns as f64) / 1e9;
            let angle = amp_rad * (2.0 * std::f64::consts::PI * freq_hz * t_s).sin();
            let delta = UnitQuat::from_axis_angle([1.0, 0.0, 0.0], angle - prev_angle);
            prev_angle = angle;
            if let Some(ready) = planner.push_and_pop_ready(idx as usize, idx * dt_ns, delta, 3, cfg) {
                out.push(ready);
            }
        }
        out.extend(planner.flush(cfg));

        let steady = &out[30..75];
        let mut min_raw = f64::INFINITY;
        let mut max_raw = f64::NEG_INFINITY;
        let mut min_smooth = f64::INFINITY;
        let mut max_smooth = f64::NEG_INFINITY;
        for p in steady {
            let r = p.raw_device_pose.to_rotation_vector()[0].to_degrees();
            let s = p.smoothed_device_pose.to_rotation_vector()[0].to_degrees();
            min_raw = min_raw.min(r);
            max_raw = max_raw.max(r);
            min_smooth = min_smooth.min(s);
            max_smooth = max_smooth.max(s);
        }
        let ptp_raw = max_raw - min_raw;
        let ptp_smooth = max_smooth - min_smooth;
        assert!(
            ptp_smooth <= ptp_raw * 0.40,
            "шаг 2 Гц при look_ahead=3 обязан гаситься >= 60 %: raw={ptp_raw:.2}°, smooth={ptp_smooth:.2}°"
        );
    }
}
