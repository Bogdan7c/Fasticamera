//! Потолок авто-выдержки видео ради резкости при движении: план нашего AE как чёрный ящик.
//!
//! Проверяются наблюдаемые итоги плана (выдержка, ISO, достижимый отрезок), а не вызовы: резкость на свету,
//! плавное отпускание в темноте, уважение ручных выборов и защиты от мерцания.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]

use std::time::Duration;

use camera_contract::auto_exposure::{ExposureProduct, ProductReach};
use camera_contract::capabilities::FrameDuration;
use camera_contract::control::{CaptureIntent, Control, ExposureTime, Iso, ManualControl};
use camera_contract::fixtures::main_wide_camera;
use camera_contract::three_a::{
    LowLightPriority, MainsFrequency, MotionShutterCap, ThreeAProfile, VideoAutoLowLightFps,
};

use super::flicker::FlickerProtection;
use super::plan::{PlanBasis, plan_exposure};
use super::split::LowLightShutterState;
use crate::request_controls::ExposurePlan;
use crate::three_a_control::{ExposureDecision, ThreeAContext, ThreeAIntent};
use crate::three_a_own::FlickerPolicy;

/// 1/120 с в целых наносекундах так же, как его считает контракт.
const CAP: Duration = Duration::from_nanos(8_333_333);
/// Кадр 60 к/с: жёсткий предел видео-выдержки.
const FRAME_60: Duration = Duration::from_nanos(16_666_667);

fn basis(target_seconds_iso: f64, cap: MotionShutterCap) -> PlanBasis {
    PlanBasis {
        target: ExposureProduct::from_seconds_iso(target_seconds_iso).unwrap(),
        flicker: FlickerProtection::new(FlickerPolicy::NeverProtect, MainsFrequency::Hz50),
        low_light_priority: LowLightPriority::FrameRateFirst { iso_threshold: 800 },
        low_light_state: LowLightShutterState::FastFrameRate,
        photo_auto_max_shutter: Duration::from_millis(125),
        photo_manual_max_shutter: Duration::from_secs(1),
        video_auto_low_light_fps: VideoAutoLowLightFps::Off,
        motion_shutter_cap: cap,
        low_light_hysteresis_ev: 0.5,
        not_reached_tolerance_ev: 0.1,
        shortfall_report_step_ev: 0.25,
    }
}

fn plan_with(basis: &PlanBasis, profile: ThreeAProfile, controls: ManualControl) -> ExposureDecision {
    let intent = ThreeAIntent {
        profile,
        controls,
        ..ThreeAIntent::AUTOMATIC
    };
    let capabilities = main_wide_camera().capabilities;
    let context = ThreeAContext {
        intent: &intent,
        capture_intent: CaptureIntent::VideoRecord,
        capabilities: &capabilities,
        stream_frame_duration: FrameDuration::from_nanos(16_666_667),
    };
    plan_exposure(basis, &context).expect("план строится")
}

fn video_plan(basis: &PlanBasis) -> (Duration, u32) {
    sensor_of(&plan_with(basis, ThreeAProfile::Video, ManualControl::AUTOMATIC).plan)
}

fn sensor_of(plan: &ExposurePlan) -> (Duration, u32) {
    match plan {
        ExposurePlan::Sensor { exposure_time, iso } => (exposure_time.duration(), iso.value()),
        other => panic!("ожидали Sensor, получили {other:?}"),
    }
}

fn product(shutter: Duration, iso: u32) -> f64 {
    shutter.as_secs_f64() * f64::from(iso)
}

#[test]
fn the_contract_cap_is_one_hundred_twentieth_of_a_second() {
    assert_eq!(MotionShutterCap::ACTION_AND_HORIZON.max_shutter(), Some(CAP));
    assert_eq!(MotionShutterCap::Off.max_shutter(), None);
}

#[test]
fn with_enough_light_the_shutter_stays_under_the_cap_and_iso_pays_the_difference() {
    // 5 с·ISO: без потолка это кадр 16,67 мс и ISO 300; с потолком 8,33 мс и ISO 600 (ниже порога 800).
    let (free_shutter, free_iso) = video_plan(&basis(5.0, MotionShutterCap::Off));
    assert_eq!(
        free_shutter, FRAME_60,
        "контроль: без потолка выдержка тянется до кадра"
    );
    assert_eq!(free_iso, 300);

    let (shutter, iso) = video_plan(&basis(5.0, MotionShutterCap::ACTION_AND_HORIZON));
    assert!(shutter <= CAP, "{shutter:?} длиннее 1/120 с");
    assert_eq!(iso, 600, "ISO доплачивает недостающий свет");
    assert!(
        (product(shutter, iso) / 5.0 - 1.0).abs() < 0.01,
        "яркость цели сохранена"
    );
}

#[test]
fn a_bright_scene_already_shorter_than_the_cap_is_untouched() {
    let capped = video_plan(&basis(0.2, MotionShutterCap::ACTION_AND_HORIZON));
    let free = video_plan(&basis(0.2, MotionShutterCap::Off));
    assert_eq!(capped, free);
    assert!(capped.0 < CAP);
}

#[test]
fn the_cap_is_released_smoothly_when_the_light_runs_out() {
    // Сцена темнеет на 1/8 ступени за шаг (1/8 ступени света за кадр — уже быстрый закат).
    let step = 2.0_f64.powf(1.0 / 8.0);
    let mut target = 2.0;
    let mut previous: Option<(Duration, u32)> = None;
    let mut released_with_iso_at_threshold = false;
    while target < 400.0 {
        let (shutter, iso) = video_plan(&basis(target, MotionShutterCap::ACTION_AND_HORIZON));
        if let Some((prev_shutter, prev_iso)) = previous {
            let shutter_stops = (shutter.as_secs_f64() / prev_shutter.as_secs_f64()).log2();
            let iso_stops = (f64::from(iso) / f64::from(prev_iso)).log2();
            assert!(
                shutter_stops >= -0.01,
                "выдержка не должна падать в темноте: {shutter_stops}"
            );
            assert!(
                shutter_stops <= 0.125 + 0.02,
                "скачок выдержки {shutter_stops} ступени за кадр"
            );
            assert!(
                iso_stops.abs() <= 0.125 + 0.02,
                "скачок ISO {iso_stops} ступени за кадр"
            );
        }
        if shutter > CAP && shutter < FRAME_60 {
            // Потолок отпущен, кадр ещё не исчерпан: ISO стоит ровно на пороге.
            assert!((i64::from(iso) - 800).abs() <= 1, "ISO {iso} вместо порога 800");
            released_with_iso_at_threshold = true;
        }
        previous = Some((shutter, iso));
        target *= step;
    }
    assert!(
        released_with_iso_at_threshold,
        "промежуточная зона отпускания не встретилась"
    );
    let (final_shutter, _) = previous.unwrap();
    assert_eq!(
        final_shutter, FRAME_60,
        "в полной темноте потолок снят полностью: выдержка до кадра"
    );
}

#[test]
fn off_cap_changes_nothing_for_standard_and_off_stabilization() {
    for target in [0.2, 5.0, 40.0, 400.0] {
        let free = video_plan(&basis(target, MotionShutterCap::Off));
        assert!(free.0 >= Duration::from_millis(1));
        let default_basis = basis(target, MotionShutterCap::default());
        assert_eq!(video_plan(&default_basis), free, "умолчание = «потолка нет»");
    }
}

#[test]
fn photo_profile_ignores_the_motion_cap() {
    // Профиль «Фото»: потолок не должен ограничивать выдержку, только видео.
    let intent = ThreeAIntent {
        profile: ThreeAProfile::Photo,
        ..ThreeAIntent::AUTOMATIC
    };
    let capabilities = main_wide_camera().capabilities;
    let context = ThreeAContext {
        intent: &intent,
        capture_intent: CaptureIntent::Preview,
        capabilities: &capabilities,
        stream_frame_duration: FrameDuration::from_nanos(16_666_667),
    };
    let capped = plan_exposure(&basis(5.0, MotionShutterCap::ACTION_AND_HORIZON), &context).unwrap();
    let free = plan_exposure(&basis(5.0, MotionShutterCap::Off), &context).unwrap();
    assert_eq!(sensor_of(&capped.plan), sensor_of(&free.plan));
}

#[test]
fn manual_shutter_and_manual_iso_choices_are_never_capped() {
    let cap_basis = basis(5.0, MotionShutterCap::ACTION_AND_HORIZON);
    let manual_shutter = ManualControl {
        shutter: Control::Manual(ExposureTime::new(Duration::from_millis(12)).unwrap()),
        ..ManualControl::AUTOMATIC
    };
    let decision = plan_with(&cap_basis, ThreeAProfile::Video, manual_shutter);
    assert_eq!(
        sensor_of(&decision.plan).0,
        Duration::from_millis(12),
        "ручная выдержка сильнее потолка"
    );

    let manual_iso = ManualControl {
        iso: Control::Manual(Iso::new(300).unwrap()),
        ..ManualControl::AUTOMATIC
    };
    let (shutter, iso) = sensor_of(&plan_with(&cap_basis, ThreeAProfile::Video, manual_iso).plan);
    assert_eq!(iso, 300);
    assert_eq!(
        shutter, FRAME_60,
        "закреплённый ISO: выдержку подбираем как без потолка"
    );
}

#[test]
fn flicker_protection_wins_over_the_cap_and_keeps_the_shutter_a_multiple_of_the_period() {
    let protected = |mains: MainsFrequency| PlanBasis {
        flicker: FlickerProtection::new(FlickerPolicy::AlwaysProtect, mains),
        ..basis(5.0, MotionShutterCap::ACTION_AND_HORIZON)
    };
    // 50 Гц: период 10 мс длиннее потолка 8,33 мс — побеждает защита, выдержка ровно 10 мс.
    let (shutter_50, iso_50) = video_plan(&protected(MainsFrequency::Hz50));
    assert_eq!(shutter_50, Duration::from_millis(10));
    assert_eq!(iso_50, 500);
    // 60 Гц: период 8 333 333 нс равен потолку до наносекунды.
    let (shutter_60, _) = video_plan(&protected(MainsFrequency::Hz60));
    assert_eq!(shutter_60, CAP);
    assert_eq!(
        FlickerProtection::new(FlickerPolicy::AlwaysProtect, MainsFrequency::Hz60).period(),
        MotionShutterCap::ACTION_AND_HORIZON.max_shutter()
    );
}

#[test]
fn the_cap_does_not_narrow_the_reachable_product_range_reported_to_the_renderer() {
    let capped = plan_with(
        &basis(5.0, MotionShutterCap::ACTION_AND_HORIZON),
        ThreeAProfile::Video,
        ManualControl::AUTOMATIC,
    );
    let free = plan_with(
        &basis(5.0, MotionShutterCap::Off),
        ThreeAProfile::Video,
        ManualControl::AUTOMATIC,
    );
    assert_eq!(capped.reach, free.reach);
    assert!(matches!(capped.reach, ProductReach::Between { .. }));
}

#[test]
fn auto_low_light_fps_keeps_its_dark_stretch_but_the_cap_still_limits_bright_frames() {
    let allow_drop = |target: f64, state: LowLightShutterState| PlanBasis {
        video_auto_low_light_fps: VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 },
        low_light_state: state,
        ..basis(target, MotionShutterCap::ACTION_AND_HORIZON)
    };
    // Очень темно: кадр растянут сверх номинального (до 1/30 с), потолок на растяжение не влияет.
    let (dark_shutter, _) = video_plan(&allow_drop(30.0, LowLightShutterState::FastFrameRate));
    assert!(dark_shutter > FRAME_60, "{dark_shutter:?}");
    // Светло: быстрый режим — выдержка под потолком.
    let (bright_shutter, bright_iso) = video_plan(&allow_drop(5.0, LowLightShutterState::FastFrameRate));
    assert!(bright_shutter <= CAP, "{bright_shutter:?}");
    assert_eq!(bright_iso, 600);
}

#[test]
fn shutter_first_priority_still_releases_the_cap_at_the_default_iso_threshold() {
    let shutter_first = PlanBasis {
        low_light_priority: LowLightPriority::ShutterFirst,
        ..basis(10.0, MotionShutterCap::ACTION_AND_HORIZON)
    };
    let (shutter, iso) = video_plan(&shutter_first);
    assert!(
        shutter > CAP && shutter < FRAME_60,
        "в темноте потолок отпущен частично: {shutter:?}"
    );
    assert_eq!(
        iso,
        LowLightPriority::DEFAULT_ISO_THRESHOLD,
        "ISO стоит на пороге по умолчанию"
    );
}
