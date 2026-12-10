//! Тесты трекера вертикали и расчёта поправки крена.

use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravityVector;

use super::*;
use crate::config::VideoOrientationHint;

fn gravity(t_ns: i64, x: f32, y: f32, z: f32) -> GravitySample {
    GravitySample {
        time: BoottimeNanos::from_nanos(t_ns),
        vector: GravityVector { x, y, z },
    }
}

#[test]
fn landscape_upright_gives_zero_roll_and_360_spin_stays_locked() {
    let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
    // Телефон в ландшафте (верх телефона влево: +y устройства влево, +x вверх) -> вверх в мире = +x устройства!
    let mut tracker = HorizonTracker::new();
    let initial_g = gravity(0, 9.81, 0.0, 0.0);
    let up0 = tracker.update(0, UnitQuat::IDENTITY, Some(initial_g)).expect("init");
    let decision0 = compute_horizon_roll_decision(
        HorizonBehavior::Full360Lock,
        Some(up0),
        &axes,
        VideoOrientationHint::Landscape0,
        0.6,
    );
    assert!(decision0.measured_roll_rad.abs() < 1e-6, "ландшафт = 0°: {decision0:?}");

    // Поворачиваем корпус вокруг оси камеры +z (= -z устройства) на 135°.
    let angle = 135.0_f64.to_radians();
    let delta_dev = UnitQuat::from_axis_angle([0.0, 0.0, -1.0], angle);
    let up1 = tracker.update(16_666_667, delta_dev, None).expect("gyro track");
    let decision1 = compute_horizon_roll_decision(
        HorizonBehavior::Full360Lock,
        Some(up1),
        &axes,
        VideoOrientationHint::Landscape0,
        0.6,
    );
    assert!(
        (decision1.measured_roll_rad + decision1.correction_roll_rad).abs() < 1e-6,
        "крен должен полностью компенсироваться: {decision1:?}"
    );
    assert!(
        (decision1.measured_roll_rad - angle).abs() < 1e-6,
        "ожидали 135°, получили {}",
        decision1.measured_roll_rad.to_degrees()
    );
    // Проверяем итоговую мировую ориентацию камеры после коррекции: R_cam · R_corr == IDENTITY.
    let r_cam = UnitQuat::from_axis_angle([0.0, 0.0, 1.0], angle);
    let r_world_after = r_cam.then(roll_correction_to_camera_quat(decision1.correction_roll_rad));
    assert!(
        r_world_after.angular_distance(UnitQuat::IDENTITY) < 1e-6,
        "поправка крена должна возвращать в 0°: ошибка {} рад",
        r_world_after.angular_distance(UnitQuat::IDENTITY)
    );
}

#[test]
fn leveling_is_exact_at_25_deg_and_saturates_smoothly_at_90_deg() {
    let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
    let max_roll = 35.0_f64.to_radians();

    let tilt_25 = 25.0_f64.to_radians();
    let up_25 = [tilt_25.cos(), tilt_25.sin(), 0.0];
    let d25 = compute_horizon_roll_decision(
        HorizonBehavior::Leveling,
        Some(up_25),
        &axes,
        VideoOrientationHint::Landscape0,
        max_roll,
    );
    let residual_25 = (d25.measured_roll_rad + d25.correction_roll_rad).abs().to_degrees();
    assert!(residual_25 < 0.05, "на 25° ошибка {residual_25}° > 0.05°");

    let tilt_90 = 90.0_f64.to_radians();
    let up_90 = [tilt_90.cos(), tilt_90.sin(), 0.0];
    let d90 = compute_horizon_roll_decision(
        HorizonBehavior::Leveling,
        Some(up_90),
        &axes,
        VideoOrientationHint::Landscape0,
        max_roll,
    );
    assert!(d90.clamped);
    assert!(d90.correction_roll_rad.abs() <= max_roll + 1e-6);
}

#[test]
fn shock_acceleration_is_rejected_by_tracker() {
    let mut tracker = HorizonTracker::new();
    tracker.update(0, UnitQuat::IDENTITY, Some(gravity(0, 9.81, 0.0, 0.0)));
    // Ложный удар 25 м/с² вниз/вбок не должен сбить вертикаль.
    let up = tracker
        .update(
            20_000_000,
            UnitQuat::IDENTITY,
            Some(gravity(20_000_000, 0.0, 25.0, 0.0)),
        )
        .expect("up");
    assert!((up[0] - 1.0).abs() < 1e-6 && up[1].abs() < 1e-6);
}

#[test]
fn portrait_and_reverse_orientations_align_upright_to_zero_and_level_tilts() {
    let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
    let max_roll = 7.45_f64.to_radians();

    // Прямой портрет (90°): в Android +y устройства смотрит строго вверх.
    let up_portrait = [0.0, 1.0, 0.0];
    for behavior in [HorizonBehavior::Leveling, HorizonBehavior::Full360Lock] {
        let d = compute_horizon_roll_decision(
            behavior,
            Some(up_portrait),
            &axes,
            VideoOrientationHint::Portrait90,
            max_roll,
        );
        assert!(d.measured_roll_rad.abs() < 1e-6, "портрет прямо = 0°: {d:?}");
        assert!(d.correction_roll_rad.abs() < 1e-6, "портрет поправка = 0°: {d:?}");
        assert!(!d.clamped);
    }

    // Перевёрнутый ландшафт (180°): -x устройства вверх; перевёрнутый портрет (270°): -y устройства вверх.
    let d_rev_land = compute_horizon_roll_decision(
        HorizonBehavior::Full360Lock,
        Some([-1.0, 0.0, 0.0]),
        &axes,
        VideoOrientationHint::ReverseLandscape180,
        max_roll,
    );
    assert!(d_rev_land.correction_roll_rad.abs() < 1e-6, "180° прямо = 0°");

    let d_rev_port = compute_horizon_roll_decision(
        HorizonBehavior::Full360Lock,
        Some([0.0, -1.0, 0.0]),
        &axes,
        VideoOrientationHint::ReversePortrait270,
        max_roll,
    );
    assert!(d_rev_port.correction_roll_rad.abs() < 1e-6, "270° прямо = 0°");

    // Наклон портрета на +5° по часовой (вдоль +7.45° предела): компенсируется точно и без зажима.
    let tilt_5 = 5.0_f64.to_radians();
    let up_tilt_5 = [-tilt_5.sin(), tilt_5.cos(), 0.0];
    let d5 = compute_horizon_roll_decision(
        HorizonBehavior::Leveling,
        Some(up_tilt_5),
        &axes,
        VideoOrientationHint::Portrait90,
        max_roll,
    );
    assert!((d5.measured_roll_rad.to_degrees() - 5.0).abs() < 1e-3);
    assert!((d5.correction_roll_rad.to_degrees() + 5.0).abs() < 1e-3);
    // Проверяем вектор выборки R_corr · target_up == up_cam!
    let up_cam_5 = axes.to_camera(up_tilt_5);
    let q_corr_5 = roll_correction_to_camera_quat(d5.correction_roll_rad);
    let [tx, ty] = VideoOrientationHint::Portrait90.target_up_in_buffer();
    let sampled_5 = q_corr_5.rotate_vec([tx, ty, 0.0]);
    assert!(
        (sampled_5[0] - up_cam_5[0]).abs() < 1e-6 && (sampled_5[1] - up_cam_5[1]).abs() < 1e-6,
        "выборка {sampled_5:?} обязана совпасть с вертикалью сенсора {up_cam_5:?}"
    );

    // Перекрут 20° в 4K Leveling мягко зажимается до <= max_roll.
    let tilt_20 = 20.0_f64.to_radians();
    let d20 = compute_horizon_roll_decision(
        HorizonBehavior::Leveling,
        Some([-tilt_20.sin(), tilt_20.cos(), 0.0]),
        &axes,
        VideoOrientationHint::Portrait90,
        max_roll,
    );
    assert!(d20.clamped);
    assert!(d20.correction_roll_rad.abs() <= max_roll + 1e-6);

    // Полный 135° поворот в портретном 1080p Full360Lock возвращает верх идеально на (-1, 0).
    let tilt_135 = 135.0_f64.to_radians();
    let up_135 = [-tilt_135.sin(), tilt_135.cos(), 0.0];
    let d135 = compute_horizon_roll_decision(
        HorizonBehavior::Full360Lock,
        Some(up_135),
        &axes,
        VideoOrientationHint::Portrait90,
        max_roll,
    );
    let up_cam_135 = axes.to_camera(up_135);
    let sampled_135 = roll_correction_to_camera_quat(d135.correction_roll_rad).rotate_vec([tx, ty, 0.0]);
    assert!(
        (sampled_135[0] - up_cam_135[0]).abs() < 1e-6 && (sampled_135[1] - up_cam_135[1]).abs() < 1e-6,
        "135° 360° Lock должен отобразить (-1, 0) в {up_cam_135:?}, получили {sampled_135:?}"
    );
}

#[test]
fn leveling_correction_is_continuous_through_a_full_turn_of_the_phone() {
    // Телефон проворачивают на полный оборот в 4K Leveling: поправка обязана меняться без скачков,
    // в том числе при проходе через ±180°, где раньше знак упора менялся за один кадр (+30° → −30°).
    let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
    let max_roll = 30.0_f64.to_radians();
    let step = 0.25_f64.to_radians();
    let correction_at = |roll: f64| {
        compute_horizon_roll_decision(
            HorizonBehavior::Leveling,
            Some([roll.cos(), roll.sin(), 0.0]),
            &axes,
            VideoOrientationHint::Landscape0,
            max_roll,
        )
        .correction_roll_rad
    };
    let mut previous = correction_at(-std::f64::consts::PI + 1e-6);
    let mut largest_jump = 0.0_f64;
    let mut roll = -std::f64::consts::PI + step;
    while roll < std::f64::consts::PI {
        let current = correction_at(roll);
        largest_jump = largest_jump.max((current - previous).abs());
        assert!(current.abs() <= max_roll + 1e-9);
        previous = current;
        roll += step;
    }
    // Замыкаем оборот: значение у +180° обязано совпасть со значением у −180°.
    largest_jump = largest_jump.max((correction_at(-std::f64::consts::PI + 1e-6) - previous).abs());
    assert!(
        largest_jump <= step * 1.01,
        "поправка крена прыгнула на {}° за шаг {}°",
        largest_jump.to_degrees(),
        step.to_degrees()
    );
    // За пределом (от упора до 90°) кадр честно помечен как упёршийся.
    let beyond = compute_horizon_roll_decision(
        HorizonBehavior::Leveling,
        Some([60.0_f64.to_radians().cos(), 60.0_f64.to_radians().sin(), 0.0]),
        &axes,
        VideoOrientationHint::Landscape0,
        max_roll,
    );
    assert!(beyond.clamped);
    assert!((beyond.correction_roll_rad.abs() - max_roll).abs() < 0.2_f64.to_radians());
}

#[test]
fn roll_decision_follows_continuous_up_direction_between_quarter_turns() {
    // «Верх» на полпути между портретом и альбомом (45°): телефон, наклонённый ровно на эти 45°,
    // считается стоящим прямо, а портретный хват — заваленным на 45°.
    let axes = GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back);
    let halfway = UpDirection::from_clockwise_rad(std::f64::consts::FRAC_PI_4);
    let tilt = std::f64::consts::FRAC_PI_4;
    let up_between = [tilt.sin(), tilt.cos(), 0.0];
    let aligned = compute_horizon_roll_decision(HorizonBehavior::Full360Lock, Some(up_between), &axes, halfway, 0.6);
    assert!(aligned.measured_roll_rad.abs() < 1e-9, "{aligned:?}");

    let portrait_hold =
        compute_horizon_roll_decision(HorizonBehavior::Full360Lock, Some([0.0, 1.0, 0.0]), &axes, halfway, 0.6);
    assert!(
        (portrait_hold.measured_roll_rad.abs() - std::f64::consts::FRAC_PI_4).abs() < 1e-9,
        "{portrait_hold:?}"
    );
    assert!((portrait_hold.measured_roll_rad + portrait_hold.correction_roll_rad).abs() < 1e-9);
}

#[test]
fn engagement_is_instant_from_first_frame_and_eased_when_gravity_arrives_later() {
    let frame_ns = 16_666_667_i64;

    // Вертикаль есть с первого кадра: удержание сразу в полную силу.
    let mut immediate = HorizonEngagement::default();
    assert_eq!(immediate.weight_at(0, HorizonReference::Gravity), 1.0);
    assert_eq!(immediate.weight_at(frame_ns, HorizonReference::Gravity), 1.0);

    // Вертикаль появилась позже: вес растёт от нуля без скачка и доходит до единицы за 0.4 с.
    let mut late = HorizonEngagement::default();
    assert_eq!(late.weight_at(0, HorizonReference::Unavailable), 0.0);
    assert_eq!(late.weight_at(frame_ns, HorizonReference::Unavailable), 0.0);
    let mut previous = 0.0;
    let mut largest_step = 0.0_f64;
    for frame in 2..40 {
        let weight = late.weight_at(frame * frame_ns, HorizonReference::Gravity);
        assert!(weight >= previous, "вес не убывает");
        largest_step = largest_step.max(weight - previous);
        previous = weight;
    }
    assert_eq!(previous, 1.0);
    assert!(
        largest_step < 0.08,
        "включение без скачка: наибольший шаг веса {largest_step}"
    );

    // Сброс возвращает к началу: после него вертикаль «с первого кадра» снова включается сразу.
    late.reset();
    assert_eq!(late.weight_at(100 * frame_ns, HorizonReference::Gravity), 1.0);
}
