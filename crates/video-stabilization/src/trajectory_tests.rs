//! Тесты планировщика траектории: нулевая фаза, отсутствие ползучести, частотная характеристика по
//! режимам и частотам кадров, потолок очереди и сужение окна на проводке.

use video_contract::{PanResponseCurve, StabilizationSensitivity, VideoFps};

use std::time::Duration;

use super::*;
use crate::latency_budget::{
    MAX_LOOK_AHEAD_FRAMES, StabilizationLatencyBudgets, StabilizationLatencyBudgetsSpec, look_ahead_frames,
};

/// Частоты кадров, на которых проверяется независимость фильтра от частоты (включая `25 к/с` PAL).
const FRAME_RATES_HZ: [f64; 5] = [24.0, 25.0, 30.0, 50.0, 60.0];

fn settings(mode: StabilizationMode, sensitivity: u8, pan_response: PanResponseCurve) -> StabilizationSettings {
    StabilizationSettings {
        mode,
        sensitivity: StabilizationSensitivity::try_from(sensitivity).expect("sens"),
        pan_response,
    }
}

/// Глубина очереди, которую приложение запросит для режима на частоте `fps_hz` (ближайшее целое к бюджету).
fn depth_for(mode: StabilizationMode, fps_hz: f64) -> usize {
    depth_within(default_budget(mode), fps_hz)
}

/// Глубина очереди под произвольный бюджет на частоте `fps_hz` (в том числе вне [`VideoFps`], как `25 к/с`).
fn depth_within(budget: Duration, fps_hz: f64) -> usize {
    ((budget.as_secs_f64() * fps_hz).round() as usize).clamp(1, MAX_LOOK_AHEAD_FRAMES)
}

/// Бюджет задержки режима по умолчанию.
fn default_budget(mode: StabilizationMode) -> Duration {
    StabilizationLatencyBudgets::DEFAULT.for_mode(mode)
}

/// Очередь с потолком `depth` кадров и бюджетом режима по умолчанию.
fn default_window(mode: StabilizationMode, depth: usize) -> LookAheadWindow {
    LookAheadWindow {
        max_frames: depth,
        time_budget: default_budget(mode),
    }
}

/// Бюджеты, выбранные при запуске (миллисекунды).
fn chosen_budgets(standard_ms: u64, action_ms: u64) -> StabilizationLatencyBudgets {
    StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
        standard: Duration::from_millis(standard_ms),
        action_and_horizon: Duration::from_millis(action_ms),
    })
    .expect("бюджеты в пределах")
}

/// Ровные метки времени кадров на частоте `fps_hz`.
fn uniform_times_ns(fps_hz: f64, count: usize) -> Vec<i64> {
    (0..count)
        .map(|index| (index as f64 * 1e9 / fps_hz).round() as i64)
        .collect()
}

/// Метки времени «как на горячем телефоне»: дрожание до `±3 мс` и выпавшие кадры (каждый 37-й).
fn irregular_times_ns(fps_hz: f64, count: usize) -> Vec<i64> {
    let jitter_pattern_ms = [0.0, 2.1, -1.4, 3.0, -2.7, 0.6, -3.0, 1.9];
    (0..count + count / 37 + 1)
        .filter(|index| index % 37 != 20)
        .take(count)
        .map(|index| {
            let jitter_ns = jitter_pattern_ms[index % jitter_pattern_ms.len()] * 1e6;
            (index as f64 * 1e9 / fps_hz + jitter_ns).round() as i64
        })
        .collect()
}

/// Прогоняет планировщик с бюджетом режима по умолчанию и потолком `depth` кадров.
fn run_yaw(
    config: StabilizationSettings,
    depth: usize,
    times_ns: &[i64],
    yaw_at: impl Fn(f64) -> f64,
) -> Vec<PlannedFramePose<usize>> {
    run_yaw_in(config, default_window(config.mode, depth), times_ns, yaw_at)
}

/// Прогоняет планировщик по траектории рыскания `yaw_at(t)` и возвращает кадры в порядке выдачи.
fn run_yaw_in(
    config: StabilizationSettings,
    window: LookAheadWindow,
    times_ns: &[i64],
    yaw_at: impl Fn(f64) -> f64,
) -> Vec<PlannedFramePose<usize>> {
    let mut planner = LookAheadPlanner::<usize>::new();
    let mut previous_yaw = yaw_at(times_ns[0] as f64 / 1e9);
    let mut frames = Vec::with_capacity(times_ns.len());
    for (index, &time_ns) in times_ns.iter().enumerate() {
        let yaw = yaw_at(time_ns as f64 / 1e9);
        let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], yaw - previous_yaw);
        previous_yaw = yaw;
        frames.extend(planner.push_and_pop_ready(index, time_ns, delta, window, config));
    }
    frames.extend(planner.flush(window, config));
    frames
}

fn yaw_of(pose: UnitQuat) -> f64 {
    pose.to_rotation_vector()[1]
}

/// Доля амплитуды синусоиды частоты `freq_hz`, остающаяся в сглаженной траектории (`0` — погашена).
fn sine_gain(config: StabilizationSettings, depth: usize, fps_hz: f64, freq_hz: f64) -> f64 {
    sine_gain_in(config, default_window(config.mode, depth), fps_hz, freq_hz)
}

/// То же для произвольной очереди `look-ahead` (бюджет, выбранный при запуске).
fn sine_gain_in(config: StabilizationSettings, window: LookAheadWindow, fps_hz: f64, freq_hz: f64) -> f64 {
    let amplitude = 0.5_f64.to_radians();
    let count = (fps_hz * 6.0) as usize;
    let times_ns = uniform_times_ns(fps_hz, count);
    let omega = 2.0 * std::f64::consts::PI * freq_hz;
    let frames = run_yaw_in(config, window, &times_ns, |t| amplitude * (omega * t).sin());
    // Синхронное детектирование по целому числу периодов в установившейся части.
    let start = (fps_hz * 1.0) as usize;
    let periods = (4.0 * freq_hz).floor().max(1.0);
    let end = start + (periods / freq_hz * fps_hz).round() as usize;
    let (mut in_phase, mut quadrature) = (0.0, 0.0);
    for frame in &frames[start..end] {
        let phase = omega * times_ns[frame.payload] as f64 / 1e9;
        let value = yaw_of(frame.smoothed_device_pose);
        in_phase += value * phase.sin();
        quadrature += value * phase.cos();
    }
    2.0 * in_phase.hypot(quadrature) / (end - start) as f64 / amplitude
}

#[test]
fn sharp_90_deg_turn_and_stop_has_zero_overshoot_and_flush_drains_all() {
    let mut planner = LookAheadPlanner::<usize>::new();
    let cfg = settings(StabilizationMode::Action, 85, PanResponseCurve::LockedHold);
    let look_ahead = 5usize;
    let window = default_window(cfg.mode, look_ahead);
    let dt_ns = 16_666_667_i64;
    let step_90 = std::f64::consts::FRAC_PI_2 / 12.0;

    let mut outputs = Vec::new();
    for frame_id in 0..45 {
        // Кадры 0..9: покой; 10..21: резкий поворот на 90°; 22..44: жёсткий стоп.
        let dy = if (10..22).contains(&frame_id) { step_90 } else { 0.0 };
        let delta = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], dy);
        if let Some(ready) = planner.push_and_pop_ready(frame_id, frame_id as i64 * dt_ns, delta, window, cfg) {
            outputs.push(ready);
        }
    }
    assert_eq!(planner.pending_len(), look_ahead);
    outputs.extend(planner.flush(window, cfg));
    assert_eq!(outputs.len(), 45);
    assert_eq!(planner.pending_len(), 0);

    // Проверяем строгий порядок FIFO и отсутствие перехлёста за 90° (π/2).
    for (idx, out) in outputs.iter().enumerate() {
        assert_eq!(out.payload, idx);
        let yaw = yaw_of(out.smoothed_device_pose);
        assert!(
            (-1e-9..=std::f64::consts::FRAC_PI_2 + 1e-9).contains(&yaw),
            "перехлёст на кадре {idx}: yaw = {}°",
            yaw.to_degrees()
        );
    }
}

#[test]
fn constant_pan_has_zero_lag_at_every_frame_rate_even_with_jitter_and_dropped_frames() {
    // Проводка 30°/с: у симметричного окна сглаженная поза обязана совпадать с сырой в каждом кадре,
    // включая разгон окна в начале и хвост flush. Отставание 1 мс дало бы 0.03°.
    let pan_rad_s = 30.0_f64.to_radians();
    for mode in [StabilizationMode::Standard, StabilizationMode::Action] {
        for pan_response in [PanResponseCurve::AdaptiveRelease, PanResponseCurve::LockedHold] {
            let cfg = settings(mode, 50, pan_response);
            for fps_hz in FRAME_RATES_HZ {
                let count = (fps_hz * 3.0) as usize;
                for (label, times_ns) in [
                    ("ровные метки", uniform_times_ns(fps_hz, count)),
                    ("дрожание и выпавшие кадры", irregular_times_ns(fps_hz, count)),
                ] {
                    let frames = run_yaw(cfg, depth_for(mode, fps_hz), &times_ns, |t| pan_rad_s * t);
                    assert_eq!(frames.len(), count);
                    let worst_lag_deg = frames
                        .iter()
                        .map(|frame| frame.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY))
                        .fold(0.0_f64, f64::max)
                        .to_degrees();
                    assert!(
                        worst_lag_deg < 0.003,
                        "{mode:?} {pan_response:?} {fps_hz} к/с, {label}: расхождение {worst_lag_deg:.5}° \
                         = отставание {:.2} мс",
                        worst_lag_deg / 30.0 * 1e3
                    );
                }
            }
        }
    }
}

#[test]
fn picture_stands_still_one_window_after_the_hand_stops() {
    // Проводка 40°/с, затем рука замирает. Через «бюджет + два кадра» сглаженная поза обязана точно
    // равняться сырой: окно конечное и симметричное, ползти нечему. Старое окно с прошлым до 2.6σ
    // (до 500 мс) продолжало тянуть картинку ещё 120–250 мс.
    let pan_rad_s = 40.0_f64.to_radians();
    let stop_s = 1.5;
    for mode in [StabilizationMode::Standard, StabilizationMode::Action] {
        let cfg = settings(mode, 100, PanResponseCurve::LockedHold);
        for fps_hz in FRAME_RATES_HZ {
            let times_ns = irregular_times_ns(fps_hz, (fps_hz * 3.0) as usize);
            let frames = run_yaw(cfg, depth_for(mode, fps_hz), &times_ns, |t| pan_rad_s * t.min(stop_s));
            let settle_s = default_budget(mode).as_secs_f64() + 2.0 / fps_hz;
            let final_yaw = pan_rad_s * stop_s;
            for frame in &frames {
                let time_s = times_ns[frame.payload] as f64 / 1e9;
                if time_s < stop_s + settle_s {
                    continue;
                }
                let creep = (yaw_of(frame.smoothed_device_pose) - final_yaw).abs();
                assert!(
                    creep < 1e-9,
                    "{mode:?} {fps_hz} к/с: через {:.0} мс после остановки картинка ещё ползёт на {:.5}°",
                    (time_s - stop_s) * 1e3,
                    creep.to_degrees()
                );
            }
        }
    }
}

#[test]
fn frequency_response_stays_within_mode_bounds_at_60_fps() {
    // Допуски — вокруг значений стенда G2 (60 к/с, чувствительность 50, окно полное):
    // Standard 1/2/3/5/8 Гц: 0.97 / 0.88 / 0.75 / 0.40 / 0.05; Action: 0.92 / 0.71 / 0.45 / 0.04 / 0.02.
    let cases = [
        (
            StabilizationMode::Standard,
            [
                (1.0, 0.93, 1.0),
                (2.0, 0.80, 0.93),
                (3.0, 0.62, 0.84),
                (5.0, 0.20, 0.52),
                (8.0, 0.0, 0.16),
            ],
        ),
        (
            StabilizationMode::Action,
            [
                (1.0, 0.86, 0.96),
                (2.0, 0.58, 0.78),
                (3.0, 0.30, 0.54),
                (5.0, 0.0, 0.12),
                (8.0, 0.0, 0.08),
            ],
        ),
    ];
    for (mode, bounds) in cases {
        let cfg = settings(mode, 50, PanResponseCurve::LockedHold);
        for (freq_hz, low, high) in bounds {
            let gain = sine_gain(cfg, depth_for(mode, 60.0), 60.0, freq_hz);
            assert!(
                (low..=high).contains(&gain),
                "{mode:?} {freq_hz} Гц: в картинке остаётся {gain:.3}, ожидали {low}..={high}"
            );
        }
    }
}

#[test]
fn smoothing_strength_is_comparable_across_frame_rates() {
    // Окно задано во времени, поэтому шаг ходьбы 2 Гц гасится сопоставимо на 24…60 к/с: расхождение с
    // 60 к/с — только из-за округления бюджета до целого числа кадров.
    for mode in [StabilizationMode::Standard, StabilizationMode::Action] {
        let cfg = settings(mode, 50, PanResponseCurve::LockedHold);
        let reference = sine_gain(cfg, depth_for(mode, 60.0), 60.0, 2.0);
        for fps_hz in FRAME_RATES_HZ {
            let gain = sine_gain(cfg, depth_for(mode, fps_hz), fps_hz, 2.0);
            assert!(
                (gain - reference).abs() < 0.12,
                "{mode:?} {fps_hz} к/с: остаток 2 Гц {gain:.3} против {reference:.3} на 60 к/с"
            );
        }
    }
}

#[test]
fn adaptive_release_tightens_pan_stop_but_leaves_walking_untouched() {
    let adaptive = settings(StabilizationMode::Action, 50, PanResponseCurve::AdaptiveRelease);
    let locked = settings(StabilizationMode::Action, 50, PanResponseCurve::LockedHold);
    let depth = depth_for(StabilizationMode::Action, 60.0);
    let times_ns = uniform_times_ns(60.0, 240);

    // Быстрая проводка 80°/с с резкой остановкой: суженное окно меньше «плывёт» вокруг остановки.
    let pan_rad_s = 80.0_f64.to_radians();
    let stop_s = 2.0;
    let worst_excursion = |config| {
        run_yaw(config, depth, &times_ns, |t| pan_rad_s * t.min(stop_s))
            .iter()
            .map(|frame| frame.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY))
            .fold(0.0_f64, f64::max)
            .to_degrees()
    };
    let (excursion_adaptive, excursion_locked) = (worst_excursion(adaptive), worst_excursion(locked));
    assert!(
        excursion_adaptive < 0.7 * excursion_locked,
        "AdaptiveRelease обязан сузить окно на проводке 80°/с: {excursion_adaptive:.3}° против {excursion_locked:.3}°"
    );

    // Ходьба: качание 2 Гц ±1.5° (устойчивая скорость ниже порога 12°/с) — окно не сужается вовсе.
    let sway = |t: f64| 1.5_f64.to_radians() * (2.0 * std::f64::consts::PI * 2.0 * t).sin();
    let walk_adaptive = run_yaw(adaptive, depth, &times_ns, sway);
    let walk_locked = run_yaw(locked, depth, &times_ns, sway);
    for (a, l) in walk_adaptive.iter().zip(&walk_locked) {
        let difference = (yaw_of(a.smoothed_device_pose) - yaw_of(l.smoothed_device_pose)).abs();
        assert!(
            difference < 1e-12,
            "кадр {}: ходьба не должна сужать окно (расхождение {difference:e} рад)",
            a.payload
        );
    }
}

#[test]
fn stabilization_delta_cancels_raw_shake_back_to_smoothed_pose() {
    let cfg = settings(StabilizationMode::Action, 90, PanResponseCurve::LockedHold);
    let times_ns = uniform_times_ns(60.0, 40);
    // Импульс +2° на кадрах 15..17 и возврат обратно.
    let frames = run_yaw(cfg, 4, &times_ns, |t| {
        if (0.25..0.28).contains(&t) {
            2.0_f64.to_radians()
        } else {
            0.0
        }
    });
    let mut smoothed_something = false;
    for frame in &frames {
        let reconstructed = frame.raw_device_pose.then(frame.device_stabilization_delta);
        assert!(
            reconstructed.angular_distance(frame.smoothed_device_pose) < 1e-10,
            "R_raw · ΔR_stab обязан равняться R_smooth"
        );
        smoothed_something |= frame.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY) > 1e-3;
    }
    assert!(
        smoothed_something,
        "импульс 2° обязан сглаживаться, иначе тест ничего не проверяет"
    );
}

#[test]
fn granted_depth_is_a_hard_cap_and_time_budget_releases_earlier_at_low_frame_rate() {
    let cfg = settings(StabilizationMode::Action, 50, PanResponseCurve::LockedHold);
    let still = UnitQuat::IDENTITY;

    // Пул выдал 6 кадров вместо 8 бюджетных: планировщик не держит больше 6 и не теряет кадры.
    let mut capped = LookAheadPlanner::<usize>::new();
    let mut released = Vec::new();
    for (index, time_ns) in uniform_times_ns(60.0, 30).into_iter().enumerate() {
        released.extend(capped.push_and_pop_ready(index, time_ns, still, default_window(cfg.mode, 6), cfg));
        assert!(
            capped.pending_len() <= 6,
            "кадр {index}: в очереди {}",
            capped.pending_len()
        );
    }
    assert_eq!(capped.pending_len(), 6);
    assert_eq!(released.len(), 24);

    // Потолок 8 кадров (посчитан для 60 к/с), а кадры идут на 30 к/с: бюджет 133 мс набирается за 4 кадра.
    let mut slow = LookAheadPlanner::<usize>::new();
    for (index, time_ns) in uniform_times_ns(30.0, 30).into_iter().enumerate() {
        let _ = slow.push_and_pop_ready(index, time_ns, still, default_window(cfg.mode, 8), cfg);
        assert!(
            slow.pending_len() <= 4,
            "30 к/с: в очереди {} кадров (267 мс задержки)",
            slow.pending_len()
        );
    }
    assert_eq!(slow.pending_len(), 4);

    // Без look-ahead будущего нет: кадр выдаётся сразу и без сглаживания (окно из одного кадра).
    let mut immediate = LookAheadPlanner::<usize>::new();
    let step = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], 0.01);
    for (index, time_ns) in uniform_times_ns(60.0, 10).into_iter().enumerate() {
        let frame = immediate
            .push_and_pop_ready(index, time_ns, step, default_window(cfg.mode, 0), cfg)
            .expect("без look-ahead кадр выдаётся сразу");
        assert_eq!(frame.payload, index);
        assert!(frame.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY) < 1e-12);
    }
}

#[test]
fn look_ahead_frames_matches_planner_depth_at_nominal_frame_rates() {
    // Число кадров, которое приложение просит у пула, обязано совпадать с тем, сколько планировщик
    // реально держит на номинальной частоте — иначе либо зря занят пул, либо недобран бюджет.
    // Проверяется и для бюджетов по умолчанию, и для выбранных при запуске (сравнение A/B на телефоне).
    let still = UnitQuat::IDENTITY;
    let budget_sets = [
        StabilizationLatencyBudgets::DEFAULT,
        chosen_budgets(100, 200),
        chosen_budgets(133, 67),
    ];
    for budgets in budget_sets {
        for mode in [
            StabilizationMode::Standard,
            StabilizationMode::Action,
            StabilizationMode::Horizon,
        ] {
            let cfg = settings(mode, 50, PanResponseCurve::AdaptiveRelease);
            for fps in [VideoFps::Fps24, VideoFps::Fps30, VideoFps::Fps50, VideoFps::Fps60] {
                let granted = look_ahead_frames(mode, fps, budgets);
                // Потолок с запасом: глубину определяет только бюджет времени.
                let window = LookAheadWindow {
                    max_frames: 16,
                    time_budget: budgets.for_mode(mode),
                };
                let mut planner = LookAheadPlanner::<usize>::new();
                for (index, time_ns) in uniform_times_ns(f64::from(fps.as_u32()), 40).into_iter().enumerate() {
                    let _ = planner.push_and_pop_ready(index, time_ns, still, window, cfg);
                }
                assert_eq!(planner.pending_len(), granted, "{budgets:?} {mode:?} {fps:?}");
            }
        }
    }
}

#[test]
fn chosen_budget_sets_the_window_width_not_only_the_queue_depth() {
    // Бюджет из конфигурации запуска обязан менять сам фильтр: шире бюджет → сильнее гасится качка шага
    // (2 Гц) и позже замирает картинка после остановки. Если планировщик брал бы ширину окна из констант,
    // а бюджет влиял бы только на глубину очереди, сравнение A/B на телефоне сравнивало бы одно и то же.
    let cfg = settings(StabilizationMode::Standard, 50, PanResponseCurve::LockedHold);
    let fps_hz = 60.0;
    let pan_rad_s = 40.0_f64.to_radians();
    let stop_s = 1.5;
    let times_ns = uniform_times_ns(fps_hz, (fps_hz * 3.0) as usize);
    let mut previous_gain = f64::INFINITY;
    for budget_ms in [67_u64, 100, 133, 200] {
        let budget = Duration::from_millis(budget_ms);
        let window = LookAheadWindow {
            max_frames: depth_within(budget, fps_hz),
            time_budget: budget,
        };
        let step_gain = sine_gain_in(cfg, window, fps_hz, 2.0);
        assert!(
            step_gain < previous_gain - 0.05,
            "бюджет {budget_ms} мс: доля качки 2 Гц {step_gain:.2} не меньше, чем при меньшем бюджете ({previous_gain:.2})"
        );
        previous_gain = step_gain;

        // После остановки руки картинка доползает ровно бюджет: за два кадра до его конца ещё движется,
        // через два кадра после — стоит.
        let frames = run_yaw_in(cfg, window, &times_ns, |t| pan_rad_s * t.min(stop_s));
        let final_yaw = pan_rad_s * stop_s;
        let creep_at = |after_stop_s: f64| {
            frames
                .iter()
                .filter(|frame| times_ns[frame.payload] as f64 / 1e9 >= stop_s + after_stop_s)
                .map(|frame| (yaw_of(frame.smoothed_device_pose) - final_yaw).abs())
                .fold(0.0_f64, f64::max)
        };
        let budget_s = budget.as_secs_f64();
        assert!(
            creep_at(budget_s - 2.0 / fps_hz) > 1e-4,
            "бюджет {budget_ms} мс: окно уже бюджета — картинка встала раньше"
        );
        assert!(
            creep_at(budget_s + 2.0 / fps_hz) < 1e-9,
            "бюджет {budget_ms} мс: окно шире бюджета — картинка ещё ползёт"
        );
    }
}

#[test]
fn flush_tail_converges_to_raw_pose_without_a_jump() {
    // Хвост очереди при остановке записи: будущее убывает, окно сужается, последний кадр — сырая поза.
    let cfg = settings(StabilizationMode::Action, 50, PanResponseCurve::LockedHold);
    let times_ns = uniform_times_ns(60.0, 120);
    let sway = |t: f64| 1.0_f64.to_radians() * (2.0 * std::f64::consts::PI * 1.5 * t).sin();
    let frames = run_yaw(cfg, 8, &times_ns, sway);
    assert_eq!(frames.len(), 120);
    let last = frames.last().expect("кадры");
    assert!(last.device_stabilization_delta.angular_distance(UnitQuat::IDENTITY) < 1e-12);
    // Виртуальная камера на хвосте не дёргается: шаг сглаженной позы не больше шага сырой.
    let max_raw_step = frames
        .windows(2)
        .map(|pair| (yaw_of(pair[1].raw_device_pose) - yaw_of(pair[0].raw_device_pose)).abs())
        .fold(0.0_f64, f64::max);
    for pair in frames.windows(2) {
        let step = (yaw_of(pair[1].smoothed_device_pose) - yaw_of(pair[0].smoothed_device_pose)).abs();
        assert!(
            step <= max_raw_step * 1.05,
            "скачок сглаженной позы на хвосте: {}°",
            step.to_degrees()
        );
    }
}
