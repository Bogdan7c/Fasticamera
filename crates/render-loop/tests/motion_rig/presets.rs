//! Готовые настройки и сценарии стендов стабилизации: режим `Action` глубиной 8 кадров и «рывок за запас».

use crate::live_orientation_rig::SpecOptions;
use crate::motion_rig::scenario::{DeviceAxis, GyroScenario, MotionTerm};
use video_contract::{HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity};
use video_stabilization::VideoOrientationHint;

/// Режим `Action` с глубиной 8 кадров и «удержанием» панорамы (форма окна сглаживания известна из модульных тестов
/// стабилизатора).
pub fn action_options() -> SpecOptions {
    SpecOptions {
        mode: StabilizationMode::Action,
        look_ahead_frames: 8,
        horizon_behavior: HorizonBehavior::Disabled,
        orientation: VideoOrientationHint::Landscape0,
        sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
        pan_response: PanResponseCurve::LockedHold,
    }
}

/// Начало и длительность «рывка» сценария [`flick_scenario`], секунды сценария.
pub const FLICK_START_S: f64 = 1.2;
pub const FLICK_DURATION_S: f64 = 0.1;
/// Безопасный отступ ограничителя (`StabilizerConfigSpec::default().safety_margin_px`), пиксели.
pub const SAFETY_MARGIN_PX: f64 = 2.0;

/// «Рывок за запас»: поворот на `16°` за `0,1 с` в момент `1,2 с` вокруг оси устройства `x` (панорама), дальше камера
/// стоит в новом положении.
pub fn flick_scenario() -> GyroScenario {
    GyroScenario::still().with_motion(
        DeviceAxis::X,
        MotionTerm::Flick {
            total_rad: 16.0_f64.to_radians(),
            starts_at_s: FLICK_START_S,
            duration_s: FLICK_DURATION_S,
        },
    )
}
