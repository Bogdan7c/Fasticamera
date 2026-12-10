//! Тесты дебаунса индикатора уровня в VIDEO Horizon: удержания, гистерезис, «нет опоры», сброс, знаки линии.

use shell_contract::clock::MonotonicNanos;

use crate::level_horizon::{
    HorizonLevelConfig, HorizonLevelConfigError, HorizonLevelStatus, HorizonLevelTracker, HorizonLeveling,
    HorizonReferenceState, VideoHorizonFacts,
};

fn at(milliseconds: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(milliseconds * 1_000_000)
}

/// Факты кадра с остатком `residual_deg` (0 — стабилизатор говорит «ровно»).
fn facts_with_residual(residual_deg: f32) -> VideoHorizonFacts {
    let leveling = if residual_deg == 0.0 {
        HorizonLeveling::Level
    } else {
        HorizonLeveling::AtLimit {
            residual_roll_rad: residual_deg.to_radians(),
        }
    };
    VideoHorizonFacts {
        counter_rotation_rad: 0.1,
        display_zoom: 1.0,
        file_tilt_rad: Some(residual_deg.to_radians()),
        leveling,
        reference: HorizonReferenceState::Available,
    }
}

fn missing_reference() -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: 0.1,
        display_zoom: 1.0,
        file_tilt_rad: None,
        leveling: HorizonLeveling::Level,
        reference: HorizonReferenceState::Missing,
    }
}

/// Подаёт `residual_deg` кадрами по 16 мс с `from_ms` до `to_ms` включительно; возвращает статус после последнего.
fn feed(
    tracker: &mut HorizonLevelTracker,
    residual_deg: f32,
    from_ms: i64,
    to_ms: i64,
    config: &HorizonLevelConfig,
) -> HorizonLevelStatus {
    let facts = facts_with_residual(residual_deg);
    let mut status = tracker.observe(&facts, at(from_ms), config);
    let mut now = from_ms;
    while now < to_ms {
        now = (now + 16).min(to_ms);
        status = tracker.observe(&facts, at(now), config);
    }
    status
}

/// Трекер, уже стоящий в «предел» (вошли устойчивым остатком 2° на 400 мс, до момента 400).
fn tracker_at_limit(config: &HorizonLevelConfig) -> HorizonLevelTracker {
    let mut tracker = HorizonLevelTracker::new();
    assert_eq!(feed(&mut tracker, 2.0, 0, 400, config), HorizonLevelStatus::AtLimit);
    tracker
}

#[test]
fn a_tracker_without_facts_has_nothing_to_draw() {
    let tracker = HorizonLevelTracker::new();
    assert!(!tracker.has_facts());
    assert_eq!(tracker.reading(), None);
}

#[test]
fn a_single_at_limit_frame_does_not_turn_the_indicator_to_at_limit() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    assert_eq!(
        tracker.observe(&facts_with_residual(0.0), at(0), &config),
        HorizonLevelStatus::Level
    );
    // Один кадр с большим остатком...
    assert_eq!(
        tracker.observe(&facts_with_residual(5.0), at(16), &config),
        HorizonLevelStatus::Level
    );
    // ...и снова ровно: отсчёт сброшен, состояние не менялось.
    assert_eq!(
        tracker.observe(&facts_with_residual(0.0), at(32), &config),
        HorizonLevelStatus::Level
    );
    // Спустя долгое время по ровным кадрам по-прежнему Level.
    assert_eq!(feed(&mut tracker, 0.0, 48, 2_000, &config), HorizonLevelStatus::Level);
}

#[test]
fn a_sustained_at_limit_enters_exactly_after_the_enter_hold() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    // 299 мс непрерывного остатка 2° — ещё Level, на 300-й — AtLimit.
    assert_eq!(feed(&mut tracker, 2.0, 0, 299, &config), HorizonLevelStatus::Level);
    assert_eq!(
        tracker.observe(&facts_with_residual(2.0), at(300), &config),
        HorizonLevelStatus::AtLimit
    );
}

#[test]
fn flicker_around_the_enter_threshold_never_enters_at_limit() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    // Остаток прыгает 1,2° / 0,9° каждые 50 мс на протяжении трёх секунд: непрерывных 300 мс «выше порога» нет.
    let mut status = HorizonLevelStatus::Level;
    for step in 0..60 {
        let residual = if step % 2 == 0 { 1.2 } else { 0.9 };
        status = tracker.observe(&facts_with_residual(residual), at(step * 50), &config);
        assert_eq!(status, HorizonLevelStatus::Level, "шаг {step}");
    }
    assert_eq!(status, HorizonLevelStatus::Level);
}

#[test]
fn the_hysteresis_band_keeps_both_states_untouched() {
    let config = HorizonLevelConfig::default();
    // Остаток 0,8° (между выходом 0,5° и входом 1,0°) не включает «предел» даже за секунды...
    let mut level = HorizonLevelTracker::new();
    assert_eq!(feed(&mut level, 0.8, 0, 3_000, &config), HorizonLevelStatus::Level);
    // ...и не выключает уже включённый.
    let mut at_limit = tracker_at_limit(&config);
    assert_eq!(
        feed(&mut at_limit, 0.8, 416, 3_000, &config),
        HorizonLevelStatus::AtLimit
    );
}

#[test]
fn leaving_at_limit_needs_the_exit_hold_of_continuous_level_frames() {
    let config = HorizonLevelConfig::default();
    let mut tracker = tracker_at_limit(&config);
    // Ровно с момента 416 мс: до 915 мс (499 мс) остаётся AtLimit, на 916-й (500 мс) — Level.
    assert_eq!(feed(&mut tracker, 0.0, 416, 915, &config), HorizonLevelStatus::AtLimit);
    assert_eq!(
        tracker.observe(&facts_with_residual(0.0), at(916), &config),
        HorizonLevelStatus::Level
    );
}

#[test]
fn flicker_around_the_exit_threshold_does_not_leave_at_limit() {
    let config = HorizonLevelConfig::default();
    let mut tracker = tracker_at_limit(&config);
    // 0,4° (ниже выхода) / 0,6° (в гистерезисе) через 100 мс: непрерывных 500 мс «ниже порога» нет.
    for step in 0..40 {
        let residual = if step % 2 == 0 { 0.4 } else { 0.6 };
        let status = tracker.observe(&facts_with_residual(residual), at(416 + step * 100), &config);
        assert_eq!(status, HorizonLevelStatus::AtLimit, "шаг {step}");
    }
}

#[test]
fn a_missing_reference_switches_immediately_and_back_without_a_hold() {
    let config = HorizonLevelConfig::default();
    let mut tracker = tracker_at_limit(&config);
    // Опоры нет: сразу NoReference, даже из «предела», без удержания.
    assert_eq!(
        tracker.observe(&missing_reference(), at(500), &config),
        HorizonLevelStatus::NoReference
    );
    // Опора вернулась с большим остатком: сразу Level (без удержания), а «предел» — по обычному дебаунсу.
    assert_eq!(
        tracker.observe(&facts_with_residual(2.0), at(516), &config),
        HorizonLevelStatus::Level
    );
    assert_eq!(
        tracker.observe(&facts_with_residual(2.0), at(816), &config),
        HorizonLevelStatus::AtLimit
    );
}

#[test]
fn missing_reference_is_not_reported_as_level_even_with_a_level_frame_verdict() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    // Покадровое «Level», но опоры нет: честно NoReference.
    let status = tracker.observe(&missing_reference(), at(0), &config);
    assert_eq!(status, HorizonLevelStatus::NoReference);
    assert_eq!(tracker.reading().expect("факты есть").file_tilt_rad, None);
}

#[test]
fn the_missing_reference_flag_alone_is_enough_even_when_the_numbers_look_fine() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    // Рендер прислал и завал, и «Level», но опору объявил отсутствующей: верим флагу, а не числам.
    let mut facts = facts_with_residual(0.0);
    facts.reference = HorizonReferenceState::Missing;
    assert_eq!(tracker.observe(&facts, at(0), &config), HorizonLevelStatus::NoReference);
}

#[test]
fn unusable_numbers_are_treated_as_no_reference_instead_of_drawing_garbage() {
    let config = HorizonLevelConfig::default();
    for bad in [f32::NAN, f32::INFINITY] {
        let mut tracker = HorizonLevelTracker::new();
        let mut facts = facts_with_residual(0.0);
        facts.counter_rotation_rad = bad;
        assert_eq!(tracker.observe(&facts, at(0), &config), HorizonLevelStatus::NoReference);
        let mut facts = facts_with_residual(0.0);
        facts.file_tilt_rad = Some(bad);
        assert_eq!(
            tracker.observe(&facts, at(16), &config),
            HorizonLevelStatus::NoReference
        );
        let mut facts = facts_with_residual(2.0);
        facts.leveling = HorizonLeveling::AtLimit { residual_roll_rad: bad };
        assert_eq!(
            tracker.observe(&facts, at(32), &config),
            HorizonLevelStatus::NoReference
        );
    }
    // Реальный Available без file_tilt (None) тоже нечем рисовать.
    let mut tracker = HorizonLevelTracker::new();
    let mut facts = facts_with_residual(0.0);
    facts.file_tilt_rad = None;
    assert_eq!(tracker.observe(&facts, at(0), &config), HorizonLevelStatus::NoReference);
}

#[test]
fn the_residual_sign_does_not_matter_for_the_limit() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    assert_eq!(feed(&mut tracker, -2.0, 0, 300, &config), HorizonLevelStatus::AtLimit);
}

#[test]
fn reset_forgets_facts_and_the_running_hold() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    // 250 мс остатка: отсчёт почти дошёл.
    assert_eq!(feed(&mut tracker, 2.0, 0, 250, &config), HorizonLevelStatus::Level);
    tracker.reset();
    assert_eq!(tracker.reading(), None, "после сброса рисовать нечего");
    // Без сброса 300-я миллисекунда включила бы «предел»; после сброса отсчёт идёт с нуля.
    assert_eq!(feed(&mut tracker, 2.0, 260, 500, &config), HorizonLevelStatus::Level);
    assert_eq!(
        tracker.observe(&facts_with_residual(2.0), at(560), &config),
        HorizonLevelStatus::AtLimit
    );
    // А сброс из уже включённого «предела» возвращает к Level.
    tracker.reset();
    assert_eq!(
        tracker.observe(&facts_with_residual(0.0), at(600), &config),
        HorizonLevelStatus::Level
    );
}

#[test]
fn advance_finishes_the_hold_by_time_alone_and_is_a_no_op_without_facts() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    assert_eq!(tracker.advance(at(1_000), &config), HorizonLevelStatus::Level);
    assert_eq!(tracker.reading(), None, "время без фактов ничего не создаёт");
    // Один кадр с остатком, затем только время: удержание досчитывается.
    tracker.observe(&facts_with_residual(2.0), at(0), &config);
    assert_eq!(tracker.advance(at(299), &config), HorizonLevelStatus::Level);
    assert_eq!(tracker.advance(at(300), &config), HorizonLevelStatus::AtLimit);
}

#[test]
fn time_going_backwards_does_not_trigger_a_switch() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    tracker.observe(&facts_with_residual(2.0), at(1_000), &config);
    assert_eq!(tracker.advance(at(500), &config), HorizonLevelStatus::Level);
}

#[test]
fn the_hold_durations_come_from_the_config() {
    let config = HorizonLevelConfig {
        enter_hold_ms: 100,
        exit_hold_ms: 50,
        ..HorizonLevelConfig::default()
    };
    let mut tracker = HorizonLevelTracker::new();
    assert_eq!(feed(&mut tracker, 2.0, 0, 99, &config), HorizonLevelStatus::Level);
    assert_eq!(feed(&mut tracker, 2.0, 100, 100, &config), HorizonLevelStatus::AtLimit);
    assert_eq!(feed(&mut tracker, 0.0, 116, 165, &config), HorizonLevelStatus::AtLimit);
    assert_eq!(feed(&mut tracker, 0.0, 166, 166, &config), HorizonLevelStatus::Level);
}

#[test]
fn the_thresholds_come_from_the_config() {
    let config = HorizonLevelConfig {
        enter_at_limit_deg: 3.0,
        exit_at_limit_deg: 2.0,
        ..HorizonLevelConfig::default()
    };
    let mut tracker = HorizonLevelTracker::new();
    assert_eq!(feed(&mut tracker, 2.5, 0, 2_000, &config), HorizonLevelStatus::Level);
    assert_eq!(
        feed(&mut tracker, 3.0, 2_016, 2_400, &config),
        HorizonLevelStatus::AtLimit
    );
}

#[test]
fn the_reading_carries_the_last_facts_and_the_line_angle_is_counter_rotation_minus_tilt() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    let facts = VideoHorizonFacts {
        counter_rotation_rad: 0.30,
        display_zoom: 1.0,
        file_tilt_rad: Some(0.05),
        leveling: HorizonLeveling::Level,
        reference: HorizonReferenceState::Available,
    };
    tracker.observe(&facts, at(0), &config);
    let reading = tracker.reading().expect("факты есть");
    assert_eq!(reading.status, HorizonLevelStatus::Level);
    assert!((reading.counter_rotation_rad - 0.30).abs() < 1e-6);
    assert!((reading.line_angle_clockwise_rad() - 0.25).abs() < 1e-6, "0,30 − 0,05");
}

#[test]
fn without_a_reference_the_line_stays_on_the_file_frame() {
    let config = HorizonLevelConfig::default();
    let mut tracker = HorizonLevelTracker::new();
    tracker.observe(&missing_reference(), at(0), &config);
    let reading = tracker.reading().expect("факты есть");
    assert!(
        (reading.line_angle_clockwise_rad() - 0.1).abs() < 1e-6,
        "ψ = 0: линия по рамке файла"
    );
}

#[test]
fn the_default_config_is_valid_and_bad_configs_are_rejected() {
    assert!(HorizonLevelConfig::default().validate().is_ok());
    let defaults = HorizonLevelConfig::default();
    let bad_thresholds = [
        HorizonLevelConfig {
            exit_at_limit_deg: 1.5,
            ..defaults
        },
        HorizonLevelConfig {
            exit_at_limit_deg: 0.0,
            ..defaults
        },
        HorizonLevelConfig {
            enter_at_limit_deg: f32::NAN,
            ..defaults
        },
    ];
    for config in bad_thresholds {
        assert!(
            matches!(config.validate(), Err(HorizonLevelConfigError::Thresholds { .. })),
            "{config:?}"
        );
    }
    let too_long = HorizonLevelConfig {
        enter_hold_ms: 60_000,
        ..defaults
    };
    assert_eq!(
        too_long.validate(),
        Err(HorizonLevelConfigError::HoldTooLong { hold_ms: 60_000 })
    );
}

#[test]
fn a_bad_horizon_level_config_fails_the_whole_screen_config() {
    let config = crate::config::ScreenConfig {
        horizon_level: HorizonLevelConfig {
            exit_at_limit_deg: 5.0,
            ..HorizonLevelConfig::default()
        },
        ..crate::config::ScreenConfig::default()
    };
    assert!(matches!(
        config.validate(),
        Err(crate::config::ScreenConfigError::HorizonLevel(
            HorizonLevelConfigError::Thresholds { .. }
        ))
    ));
    assert!(crate::config::ScreenConfig::default().validate().is_ok());
}
