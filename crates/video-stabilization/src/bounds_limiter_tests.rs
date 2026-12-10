//! Тесты ограничителя границ с памятью. Граница сенсора здесь — простая детерминированная модель:
//! сдвиг по каждой оси ограничен запасом, который линейно тает с ростом крена.

use video_contract::{DynamicFramingCenter, FramingTrackToggle, NormalizedCoord};

use super::*;

const FRAME_NS: i64 = 16_666_667;
/// Запас сдвига по каждой оси при нулевом крене, радианы.
const SWING_LIMIT_RAD: f64 = 0.04;
/// Крен, при котором запас сдвига обнуляется, радианы.
const ROLL_LIMIT_RAD: f64 = 0.5;
/// Зернистость поиска границы делением пополам: `2⁻¹⁴` от отступа, здесь меньше `1e-5` рад (`0.03` пикселя 4K).
const SEARCH_GRAIN_RAD: f64 = 1e-5;

/// Модель границы: `|swing_x|, |swing_y| ≤ запас · (1 − |roll| / предел_крена)`.
fn model_fits(correction: UnitQuat, _framing: DynamicFramingCenter, _auto_zoom: f64) -> bool {
    let (swing, roll_rad) = correction.swing_twist_z();
    let swing = swing.to_rotation_vector();
    let headroom = SWING_LIMIT_RAD * (1.0 - roll_rad.abs() / ROLL_LIMIT_RAD);
    headroom >= 0.0 && swing[0].abs() <= headroom + 1e-12 && swing[1].abs() <= headroom + 1e-12
}

fn request(swing_rad: [f64; 2], roll_rad: f64, virtual_yaw_rad: f64, frame: i64) -> ContainRequest {
    ContainRequest {
        demand: CorrectionDemand {
            swing: UnitQuat::from_rotation_vector([swing_rad[0], swing_rad[1], 0.0]),
            roll_rad,
        },
        virtual_pose: UnitQuat::from_axis_angle([0.0, 1.0, 0.0], virtual_yaw_rad),
        framing: DynamicFramingCenter::default(),
        frame_time_ns: frame * FRAME_NS,
        auto_zoom: AutoZoomPolicy::Disabled,
    }
}

/// Применённый сдвиг `(x, y)` и крен из итога ограничителя.
fn applied(bounded: &BoundedWarpParams) -> ([f64; 2], f64) {
    let (swing, roll_rad) = bounded.camera_correction.swing_twist_z();
    let swing = swing.to_rotation_vector();
    ([swing[0], swing[1]], roll_rad)
}

#[test]
fn shake_that_reached_the_edge_once_no_longer_leaks_into_the_picture() {
    // Желаемый сдвиг дрожит вокруг 0.05 рад с размахом ±0.008 при запасе 0.04: без памяти каждый кадр
    // с желаемым сдвигом за краем упирался бы ровно в край, и почти вся дрожь шла бы в картинку.
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    // Период дрожи — ровно 12 кадров, чтобы каждый цикл достигал одного и того же пика.
    let demand_at = |frame: i64| 0.05 + 0.008 * (frame as f64 * std::f64::consts::TAU / 12.0).sin();

    let mut previous: Option<(f64, f64)> = None;
    let mut worst_leak_after_first_cycle = 0.0_f64;
    for frame in 0..120 {
        let demand = demand_at(frame);
        let bounded = limiter.contain(request([0.0, demand], 0.0, 0.0, frame), &mut auto_zoom, model_fits);
        let ([_, applied_y], _) = applied(&bounded);
        assert!(
            applied_y <= SWING_LIMIT_RAD + 1e-9,
            "кадр {frame}: выход за край {applied_y}"
        );
        assert!(bounded.boundary_clamped);
        if let (Some((previous_demand, previous_applied)), true) = (previous, frame > 20) {
            // «Протечка» — насколько шаг применённого сдвига отличается от шага желаемого.
            let leak = ((applied_y - previous_applied) - (demand - previous_demand)).abs();
            worst_leak_after_first_cycle = worst_leak_after_first_cycle.max(leak);
        }
        previous = Some((demand, applied_y));
    }
    assert!(
        worst_leak_after_first_cycle < 1e-9,
        "после первого касания края дрожь обязана помещаться целиком, протечка {worst_leak_after_first_cycle}"
    );
    // Картинка при этом прижата к краю ровно пиком дрожи, а не дальше.
    assert!(
        (limiter.swing_offset_rad()[1] + 0.018).abs() < 1e-4,
        "{:?}",
        limiter.swing_offset_rad()
    );
}

#[test]
fn shake_beyond_the_edge_stays_mostly_absorbed_while_the_camera_drifts() {
    // Та же дрожь за краем, но виртуальная камера медленно движется (5°/с — обычная ходьба), и смещение
    // понемногу возвращается к центру. Память обязана и тогда удерживать основную часть дрожи вне картинки:
    // без памяти в картинку шло бы всё (доля 1.0), при слишком быстром возврате — больше половины.
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    let demand_at = |frame: i64| 0.05 + 0.008 * (frame as f64 * std::f64::consts::TAU / 12.0).sin();
    let drift_per_frame = 5.0_f64.to_radians() / 60.0;

    let mut previous: Option<(f64, f64)> = None;
    let (mut leaked, mut demanded) = (0.0_f64, 0.0_f64);
    for frame in 0..240 {
        let demand = demand_at(frame);
        let request = request([0.0, demand], 0.0, drift_per_frame * frame as f64, frame);
        let bounded = limiter.contain(request, &mut auto_zoom, model_fits);
        let applied_y = applied(&bounded).0[1];
        assert!(
            applied_y <= SWING_LIMIT_RAD + 1e-9,
            "кадр {frame}: выход за край {applied_y}"
        );
        if let (Some((previous_demand, previous_applied)), true) = (previous, frame > 24) {
            leaked += ((applied_y - previous_applied) - (demand - previous_demand)).abs();
            demanded += (demand - previous_demand).abs();
        }
        previous = Some((demand, applied_y));
    }
    let leak_share = leaked / demanded;
    assert!(
        leak_share < 0.25,
        "в картинку протекло {:.0} % дрожи",
        leak_share * 100.0
    );
}

#[test]
fn drive_into_the_edge_and_stop_has_no_bounce_and_no_motion_after_the_stop() {
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    // Желаемый сдвиг растёт до 0.07 (край на 0.04) и замирает; виртуальная камера стоит.
    let demand_at = |frame: i64| (0.002 * frame as f64).min(0.07);

    let mut previous_applied = 0.0;
    for frame in 0..90 {
        let bounded = limiter.contain(
            request([demand_at(frame), 0.0], 0.0, 0.0, frame),
            &mut auto_zoom,
            model_fits,
        );
        let ([applied_x, _], _) = applied(&bounded);
        assert!(
            applied_x >= previous_applied - SEARCH_GRAIN_RAD,
            "кадр {frame}: отскок от края"
        );
        assert!(applied_x <= SWING_LIMIT_RAD + 1e-9);
        if frame > 40 {
            assert!(
                (applied_x - previous_applied).abs() < 1e-12,
                "кадр {frame}: картинка движется после остановки руки"
            );
        }
        previous_applied = applied_x;
    }
    assert!((previous_applied - SWING_LIMIT_RAD).abs() < 1e-5);
}

#[test]
fn roll_is_held_while_swing_retreats_and_is_reduced_only_as_a_last_resort() {
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();

    // Крен 0.3 рад оставляет запас сдвига 0.016; желаемый сдвиг 0.03 не влезает.
    let bounded = limiter.contain(request([0.03, 0.0], 0.3, 0.0, 0), &mut auto_zoom, model_fits);
    let ([applied_x, _], applied_roll) = applied(&bounded);
    assert!(
        (applied_roll - 0.3).abs() < 1e-12,
        "крен обязан сохраниться: {applied_roll}"
    );
    assert!((bounded.applied_roll_rad - 0.3).abs() < 1e-12);
    assert!((applied_x - 0.016).abs() < 1e-5, "сдвиг отступил к краю: {applied_x}");
    assert!(bounded.boundary_clamped && !bounded.roll_limited);

    // Крен 0.6 рад не влезает даже с нулевым сдвигом: сдвиг обнуляется, крен уменьшается до предела.
    limiter.reset();
    let bounded = limiter.contain(request([0.03, 0.0], 0.6, 0.0, 1), &mut auto_zoom, model_fits);
    let ([applied_x, applied_y], applied_roll) = applied(&bounded);
    assert!(applied_x.abs() < 1e-12 && applied_y.abs() < 1e-12);
    assert!(
        (applied_roll - ROLL_LIMIT_RAD).abs() < 1e-4,
        "крен на пределе: {applied_roll}"
    );
    assert!(bounded.roll_limited && bounded.boundary_clamped);
    assert!((limiter.roll_offset_rad() + 0.1).abs() < 1e-4);
}

#[test]
fn overflow_on_one_axis_leaves_the_other_axis_fully_stabilized() {
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    let bounded = limiter.contain(request([0.06, -0.025], 0.0, 0.0, 0), &mut auto_zoom, model_fits);
    let ([applied_x, applied_y], _) = applied(&bounded);
    assert!(
        (applied_x - SWING_LIMIT_RAD).abs() < 1e-5,
        "ось за краем упёрлась: {applied_x}"
    );
    assert!((applied_y + 0.025).abs() < 1e-9, "вторая ось не тронута: {applied_y}");
    assert!(limiter.swing_offset_rad()[1].abs() < 1e-9);
}

#[test]
fn offset_returns_to_center_only_while_the_picture_itself_moves() {
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    // Удар в край создаёт смещение −0.03.
    limiter.contain(request([0.07, 0.0], 0.0, 0.0, 0), &mut auto_zoom, model_fits);
    let offset_after_hit = limiter.swing_offset_rad()[0];
    assert!((offset_after_hit + 0.03).abs() < 1e-5);

    // Рука вернулась и стоит: желаемый сдвиг 0, виртуальная камера неподвижна — смещение не меняется.
    for frame in 1..60 {
        let bounded = limiter.contain(request([0.0, 0.0], 0.0, 0.0, frame), &mut auto_zoom, model_fits);
        assert!(
            (applied(&bounded).0[0] - offset_after_hit).abs() < 1e-12,
            "кадр {frame}: картинка поползла"
        );
    }

    // Панорама: виртуальная камера идёт 0.004 рад/кадр (≈14°/с). Смещение возвращается не быстрее
    // разрешённой доли её пути, не проскакивает ноль и доходит до нуля.
    let mut previous_offset = offset_after_hit;
    for frame in 60..200 {
        let virtual_yaw = 0.004 * (frame - 59) as f64;
        limiter.contain(request([0.0, 0.0], 0.0, virtual_yaw, frame), &mut auto_zoom, model_fits);
        let offset = limiter.swing_offset_rad()[0];
        assert!(offset <= 1e-12, "кадр {frame}: смещение проскочило центр");
        assert!(
            offset >= previous_offset - 1e-12,
            "смещение возвращается только к центру"
        );
        assert!(
            offset - previous_offset <= RECENTER_PER_PATH * 0.004 + 1e-9,
            "кадр {frame}: возврат быстрее разрешённой доли пути"
        );
        if frame == 60 {
            assert!(offset > previous_offset, "движение картинки обязано начать возврат");
        }
        previous_offset = offset;
    }
    assert!(
        previous_offset.abs() < 1e-12,
        "за панораму смещение обязано вернуться в центр"
    );

    // Медленный дрейф виртуальной камеры (0.5°/с — телефон в неподвижных руках) возврат не разрешает.
    limiter.contain(request([0.07, 0.0], 0.0, 0.0, 200), &mut auto_zoom, model_fits);
    let offset_before_drift = limiter.swing_offset_rad()[0];
    for frame in 201..320 {
        let virtual_yaw = 0.5_f64.to_radians() * (frame - 200) as f64 / 60.0;
        limiter.contain(
            request([0.07, 0.0], 0.0, virtual_yaw, frame),
            &mut auto_zoom,
            model_fits,
        );
    }
    assert!((limiter.swing_offset_rad()[0] - offset_before_drift).abs() < 1e-12);
}

#[test]
fn reset_forgets_the_offset_and_unfittable_frame_falls_back_to_identity() {
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    limiter.contain(request([0.07, 0.02], 0.0, 0.0, 0), &mut auto_zoom, model_fits);
    assert!(limiter.swing_offset_rad()[0].abs() > 0.02);
    limiter.reset();
    assert_eq!(limiter.swing_offset_rad(), [0.0, 0.0]);
    assert_eq!(limiter.roll_offset_rad(), 0.0);

    // У сенсора нет запаса ни под что: ограничитель отдаёт тождественную поправку.
    let bounded = limiter.contain(request([0.02, 0.01], 0.2, 0.0, 1), &mut auto_zoom, |_, _, _| false);
    assert!(bounded.camera_correction.angular_distance(UnitQuat::IDENTITY) < 1e-12);
    assert!(bounded.boundary_clamped && bounded.roll_limited);
}

#[test]
fn auto_zoom_activates_near_limit_and_relaxes_smoothly() {
    let policy = AutoZoomPolicy::Enabled {
        max_zoom: 1.08,
        release_tau_s: 0.5,
    };
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    let with_zoom = |swing_y: f64, frame_time_ns: i64| ContainRequest {
        auto_zoom: policy,
        frame_time_ns,
        ..request([0.0, swing_y], 0.0, 0.0, 0)
    };

    // Модель границы: без зума вылезает, с зумом >= 1.05 влезает.
    let hit = limiter.contain(with_zoom(0.12, 0), &mut auto_zoom, |correction, _, zoom| {
        correction.angular_distance(UnitQuat::IDENTITY) <= 0.10 || zoom >= 1.05
    });
    assert!(!hit.boundary_clamped, "авто-зума хватило: поправка не урезана");
    assert!(hit.applied_auto_zoom >= 1.05 && hit.applied_auto_zoom <= 1.051);

    // Через секунду спокойной съёмки зум плавно опускается к 1.0.
    for step in 0..=60 {
        limiter.contain(
            with_zoom(0.0, 1_000_000_000 + step * FRAME_NS),
            &mut auto_zoom,
            |_, _, _| true,
        );
    }
    assert!(
        auto_zoom.current_zoom() < 1.015,
        "зум должен отпустить: {}",
        auto_zoom.current_zoom()
    );
}

#[test]
fn off_center_framing_is_pulled_toward_the_middle_before_the_correction_is_cut() {
    let mut limiter = BoundsLimiter::new();
    let mut auto_zoom = AutoZoomState::new();
    let off_center = DynamicFramingCenter {
        active: FramingTrackToggle::On,
        center_x: NormalizedCoord::try_new(0.9).expect("координата в диапазоне"),
        center_y: NormalizedCoord::CENTER,
        zoom: DynamicFramingCenter::default().zoom,
    };
    // Модель границы: виртуальный центр может уйти от середины не дальше 0.2.
    let bounded = limiter.contain(
        ContainRequest {
            framing: off_center,
            ..request([0.01, 0.0], 0.0, 0.0, 0)
        },
        &mut auto_zoom,
        |_, framing, _| (f64::from(framing.center_x.value()) - 0.5).abs() <= 0.2,
    );
    let center_x = f64::from(bounded.framing.center_x.value());
    assert!(
        (center_x - 0.7).abs() < 1e-3,
        "центр подтянут ровно до границы: {center_x}"
    );
    assert!(bounded.boundary_clamped);
    // Сама поправка стабилизации не урезана.
    assert!((applied(&bounded).0[0] - 0.01).abs() < 1e-9);
    assert_eq!(limiter.swing_offset_rad(), [0.0, 0.0]);
}
