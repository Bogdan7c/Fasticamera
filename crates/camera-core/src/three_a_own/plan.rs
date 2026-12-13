//! Чистое построение плана экспозиции нашим AE: цель + компенсация + ручные якоря → `Sensor`.
//!
//! Функция не владеет состоянием и ничего не меняет: вход — принятая «основа» плана
//! ([`PlanBasis`]) и контекст движка, выход — решение. Поэтому её можно звать для проверки
//! кандидатов (`validate`) и многократно, не боясь сдвинуть следующие планы.

use camera_contract::auto_exposure::{ExposureProduct, ProductReach};
use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso};
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::three_a::{LowLightPriority, MotionShutterCap, VideoAutoLowLightFps};
use std::time::Duration;

use super::flicker::FlickerProtection;
use super::motion_cap::{MotionCapContext, apply_motion_cap, iso_ceiling_of};
use super::split::{Anchor, LowLightShutterState, Split, SplitLimits, next_low_light_state, split, split_with_policy};
use crate::command::UnsupportedThreeA;
use crate::exposure_provenance::{DecisionSource, DivisionAnchor, ExposureProvenance, LowLightMode, MotionCapOutcome};
use crate::request_controls::ExposurePlan;
use crate::three_a_control::{ExposureDecision, ThreeAContext};
use crate::three_a_exposure_limits::{
    ShutterCapPolicy, is_video_locked, limit_manual_iso, limit_manual_shutter, longest_usable_shutter,
    manual_sensor_ranges, plan_manual_sensor,
};
use crate::three_a_status::{AdjustmentReason, ControlAdjustment, ControlParameter};

/// Всё принятое исполнителем состояние, от которого зависит план.
#[derive(Debug, Clone, Copy)]
pub(super) struct PlanBasis {
    /// Цель без компенсации: принятое предложение, память прошлого потока или стартовое.
    pub(super) target: ExposureProduct,
    pub(super) flicker: FlickerProtection,
    /// Политика снижения частоты в темноте.
    pub(super) low_light_priority: LowLightPriority,
    /// Принятое состояние гистерезиса «быстрые к/с ↔ длинная выдержка».
    pub(super) low_light_state: LowLightShutterState,
    /// Потолок авто-выдержки фото с рук.
    pub(super) photo_auto_max_shutter: Duration,
    /// Потолок ручной выдержки фото-видоискателя.
    pub(super) photo_manual_max_shutter: Duration,
    /// Политика автоснижения FPS видео в темноте (по умолчанию `Off`).
    pub(super) video_auto_low_light_fps: VideoAutoLowLightFps,
    /// Потолок авто-выдержки видео ради резкости при движении (`Action` / `Horizon`).
    pub(super) motion_shutter_cap: MotionShutterCap,
    /// Полоса гистерезиса в EV.
    pub(super) low_light_hysteresis_ev: f32,
    /// Допуск «цель достигнута», EV.
    pub(super) not_reached_tolerance_ev: f32,
    /// Шаг округления сообщаемой нехватки, EV.
    pub(super) shortfall_report_step_ev: f32,
}

pub(super) fn plan_exposure(
    basis: &PlanBasis,
    context: &ThreeAContext<'_>,
) -> Result<ExposureDecision, UnsupportedThreeA> {
    let controls = &context.intent.controls;
    let Some((iso_range, shutter_range)) = manual_sensor_ranges(context.capabilities) else {
        // Без ручного сенсора `AE_MODE_OFF` невозможен: движок сам деградирует до вендорского авто.
        return Err(UnsupportedThreeA::ManualSensor);
    };
    // Обе величины вручную: тот же план, что у вендорского AE (общий код и те же поправки).
    if let (Control::Manual(iso), Control::Manual(shutter)) = (controls.iso, controls.shutter) {
        return plan_manual_sensor(context, iso, shutter, basis.photo_manual_max_shutter);
    }

    let video_locked = is_video_locked(context);
    let auto_policy = if video_locked {
        if let Some(floor_frame_duration) = basis.video_auto_low_light_fps.floor_frame_duration()
            && floor_frame_duration > context.stream_frame_duration.as_duration()
        {
            ShutterCapPolicy::VideoAutoLowLight { floor_frame_duration }
        } else {
            ShutterCapPolicy::StrictFrameDuration
        }
    } else {
        ShutterCapPolicy::PhotoAuto {
            handheld_cap: basis.photo_auto_max_shutter,
        }
    };
    let manual_policy = if video_locked {
        ShutterCapPolicy::StrictFrameDuration
    } else {
        ShutterCapPolicy::PhotoManual {
            preview_cap: basis.photo_manual_max_shutter,
        }
    };

    let mut adjustments = Vec::new();
    // Компенсация непрерывная, без квантования шагом HAL: сенсор ведём сами.
    // Метка — из того же вычисления, что и запрос (14q): с какой компенсацией цель стала запросом.
    let (requested, stamp) = match basis.target.scaled_by_ev(f64::from(controls.exposure_bias.ev())) {
        Some(scaled) => (
            scaled,
            ExposureStamp::FromTarget {
                compensation: controls.exposure_bias,
            },
        ),
        // Произведение с компенсацией вне диапазона: запрос равен цели, компенсации в нём нет.
        None => (
            basis.target,
            ExposureStamp::FromTarget {
                compensation: ExposureBias::NONE,
            },
        ),
    };
    let anchor = match (controls.iso, controls.shutter) {
        (Control::Manual(iso), _) => Anchor::Iso(limit_manual_iso(iso, iso_range, &mut adjustments)),
        (_, Control::Manual(shutter)) => Anchor::Shutter(limit_manual_shutter(
            shutter,
            shutter_range,
            context.stream_frame_duration,
            manual_policy,
            &mut adjustments,
        )),
        (Control::Auto, Control::Auto) => Anchor::Free,
    };
    let limits = SplitLimits {
        iso_min: iso_range.min,
        iso_max: iso_range.max,
        shutter_shortest: shutter_range.shortest,
        shutter_cap: longest_usable_shutter(shutter_range, context.stream_frame_duration, auto_policy),
        nominal_frame_duration: context.stream_frame_duration.as_duration(),
    };
    let effective_state = next_low_light_state(
        basis.low_light_state,
        requested.seconds_iso(),
        limits,
        basis.flicker.period(),
        basis.low_light_priority,
        basis.low_light_hysteresis_ev,
    );
    let divided = split_with_policy(
        requested.seconds_iso(),
        anchor,
        limits,
        basis.flicker.period(),
        basis.low_light_priority,
        effective_state,
    );
    // Потолок «резкости при движении»: только видео и только полностью свободный делёж (ручной ISO или
    // выдержка — явный выбор человека). `reach` ниже считается по пределам БЕЗ потолка: потолок — выбор
    // деления между выдержкой и ISO, а не предел достижимого света, и рендеру нельзя «сужать» его диапазон.
    let (divided, motion_cap) =
        if video_locked && anchor == Anchor::Free && basis.motion_shutter_cap.max_shutter().is_some() {
            let capped = apply_motion_cap(
                divided,
                requested.seconds_iso(),
                MotionCapContext {
                    cap: basis.motion_shutter_cap,
                    iso_ceiling: iso_ceiling_of(basis.low_light_priority, limits),
                    flicker_period: basis.flicker.period(),
                    limits,
                },
            );
            let outcome = if capped == divided {
                MotionCapOutcome::Inactive
            } else {
                MotionCapOutcome::Applied
            };
            (capped, Some(outcome))
        } else {
            (divided, None)
        };
    // Нулевые границы диапазонов — нелепые характеристики камеры, а не ошибка пользователя.
    let (Ok(iso), Ok(exposure_time)) = (Iso::new(divided.iso), ExposureTime::new(divided.shutter)) else {
        return Err(UnsupportedThreeA::ManualSensor);
    };
    adjustments.extend(target_not_reached(requested, divided, basis));
    Ok(ExposureDecision {
        plan: ExposurePlan::Sensor { exposure_time, iso },
        stamp,
        adjustments,
        reach: reachable_products(anchor, limits, basis.flicker.period()),
        provenance: ExposureProvenance {
            // Кадр замера исполнитель дописывает сам: чистая функция плана видит только цель.
            source: DecisionSource::Automatic {
                measured_frame: None,
                target: Some(basis.target),
            },
            anchor: Some(match anchor {
                Anchor::Free => DivisionAnchor::Free,
                Anchor::Iso(_) => DivisionAnchor::Iso,
                Anchor::Shutter(_) => DivisionAnchor::Shutter,
            }),
            low_light: Some(match effective_state {
                LowLightShutterState::FastFrameRate => LowLightMode::FastFrameRate,
                LowLightShutterState::ExtendedShutter => LowLightMode::ExtendedShutter,
            }),
            motion_cap,
        },
    })
}

/// Произведения, между которыми `split` вообще может поставить запрос при этих закреплениях,
/// пределах и защите от мерцания.
///
/// Границы получаем тем же `split`, что строит сам запрос (крайние запросы к нему), чтобы правила
/// предела не жили в двух местах. Крайности — заведомо за любыми реальными пределами камеры.
fn reachable_products(anchor: Anchor, limits: SplitLimits, flicker_period: Option<Duration>) -> ProductReach {
    let product_of = |requested_seconds_iso: f64| {
        let divided = split(requested_seconds_iso, anchor, limits, flicker_period);
        ExposureProduct::from_seconds_iso(divided.product_seconds_iso()).ok()
    };
    match (
        product_of(UNREACHABLY_DARK_SECONDS_ISO),
        product_of(UNREACHABLY_BRIGHT_SECONDS_ISO),
    ) {
        (Some(darkest), Some(brightest)) => ProductReach::Between { darkest, brightest },
        // Нелепый предел (нулевое произведение): ограничивать подтяжку нечем.
        _ => ProductReach::Unbounded,
    }
}

/// Запрос, темнее которого не бывает ни у одной камеры (1 нс·ISO): `split` вернёт самое тёмное.
const UNREACHABLY_DARK_SECONDS_ISO: f64 = 1.0e-9;
/// Запрос, светлее которого не бывает ни у одной камеры (1e9 с·ISO): `split` вернёт самое светлое.
const UNREACHABLY_BRIGHT_SECONDS_ISO: f64 = 1.0e9;

/// Поправка «цель не достигнута», если нехватка выше допуска.
///
/// Для `ControlParameter::ExposureTarget` поля **относительные, в EV от цели**: `requested`
/// всегда 0 (цель — точка отсчёта), `applied` — нехватка, округлённая до шага конфига
/// (< 0 темнее нужного, > 0 светлее). Так поправка зависит только от нехватки, а не от
/// абсолютной цели: дрожание цели у предела не плодит `ControlsAdjusted`. `applied − requested`
/// движок отдаёт рендеру как `shortfall_ev` (ошибка не больше половины шага).
fn target_not_reached(requested: ExposureProduct, divided: Split, basis: &PlanBasis) -> Option<ControlAdjustment> {
    let achieved = ExposureProduct::from_seconds_iso(divided.product_seconds_iso()).ok()?;
    let shortfall_ev = achieved.ev_above(requested);
    if shortfall_ev.abs() <= f64::from(basis.not_reached_tolerance_ev) {
        return None;
    }
    let step = f64::from(basis.shortfall_report_step_ev);
    Some(ControlAdjustment {
        parameter: ControlParameter::ExposureTarget,
        requested: 0.0,
        applied: (shortfall_ev / step).round() * step,
        reason: AdjustmentReason::TargetNotReached,
    })
}

#[cfg(test)]
mod video_auto_low_light_tests {
    use camera_contract::capabilities::FrameDuration;
    use camera_contract::control::{CaptureIntent, Control, ManualControl};
    use camera_contract::fixtures::main_wide_camera;
    use camera_contract::three_a::ThreeAProfile;

    use super::*;
    use crate::three_a_control::ThreeAIntent;
    use crate::three_a_own::FlickerPolicy;

    fn video_basis(target_seconds_iso: f64, setting: VideoAutoLowLightFps, state: LowLightShutterState) -> PlanBasis {
        PlanBasis {
            target: ExposureProduct::from_seconds_iso(target_seconds_iso).unwrap(),
            flicker: FlickerProtection::new(FlickerPolicy::default(), camera_contract::three_a::MainsFrequency::Hz50),
            low_light_priority: LowLightPriority::FrameRateFirst { iso_threshold: 800 },
            low_light_state: state,
            photo_auto_max_shutter: Duration::from_millis(125),
            photo_manual_max_shutter: Duration::from_secs(1),
            video_auto_low_light_fps: setting,
            motion_shutter_cap: MotionShutterCap::Off,
            low_light_hysteresis_ev: 0.5,
            not_reached_tolerance_ev: 0.1,
            shortfall_report_step_ev: 0.25,
        }
    }

    #[test]
    fn off_keeps_60fps_shutter_cap_while_allow_drop_to_30_extends_in_dark_and_recovers() {
        let intent = ThreeAIntent {
            profile: ThreeAProfile::Video,
            controls: ManualControl {
                iso: Control::Auto,
                shutter: Control::Auto,
                ..ManualControl::AUTOMATIC
            },
            ..ThreeAIntent::AUTOMATIC
        };
        let caps = main_wide_camera().capabilities;
        let frame_60fps = FrameDuration::from_nanos(16_666_667);
        let ctx = ThreeAContext {
            intent: &intent,
            capture_intent: CaptureIntent::VideoRecord,
            capabilities: &caps,
            stream_frame_duration: frame_60fps,
        };

        // Очень тёмная сцена (просим 30 с·ISO): при Off на 60fps выдержка жёстко ≤ 16.67 мс.
        let off_decision = plan_exposure(
            &video_basis(30.0, VideoAutoLowLightFps::Off, LowLightShutterState::FastFrameRate),
            &ctx,
        )
        .unwrap();
        let ExposurePlan::Sensor {
            exposure_time: off_shutter,
            iso: off_iso,
        } = off_decision.plan
        else {
            panic!("ожидался ExposurePlan::Sensor");
        };
        assert!(off_shutter.duration() <= frame_60fps.as_duration());
        assert!(off_iso.value() > 800);

        // При AllowDropTo { floor_fps: 30 } та же тёмная сцена растягивает выдержку вплоть до 1/30 с.
        let low_light_decision = plan_exposure(
            &video_basis(
                30.0,
                VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 },
                LowLightShutterState::FastFrameRate,
            ),
            &ctx,
        )
        .unwrap();
        let ExposurePlan::Sensor {
            exposure_time: ll_shutter,
            ..
        } = low_light_decision.plan
        else {
            panic!("ожидался ExposurePlan::Sensor");
        };
        assert!(
            ll_shutter.duration() > frame_60fps.as_duration()
                && ll_shutter.duration() <= Duration::from_nanos(33_333_333),
            "ожидалась выдержка в (16.67ms, 33.33ms], получено {:?}",
            ll_shutter.duration()
        );

        // Когда сцена снова светлая (1.0 с·ISO <= fast_cap * 800), выдержка возвращается в предел 60fps.
        let recovered = plan_exposure(
            &video_basis(
                1.0,
                VideoAutoLowLightFps::AllowDropTo { floor_fps: 30 },
                LowLightShutterState::ExtendedShutter,
            ),
            &ctx,
        )
        .unwrap();
        let ExposurePlan::Sensor {
            exposure_time: bright_shutter,
            ..
        } = recovered.plan
        else {
            panic!("ожидался ExposurePlan::Sensor");
        };
        assert!(bright_shutter.duration() <= frame_60fps.as_duration());
    }
}
