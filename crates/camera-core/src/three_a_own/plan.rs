//! Чистое построение плана экспозиции нашим AE: цель + компенсация + ручные якоря → `Sensor`.
//!
//! Функция не владеет состоянием и ничего не меняет: вход — принятая «основа» плана
//! ([`PlanBasis`]) и контекст движка, выход — решение. Поэтому её можно звать для проверки
//! кандидатов (`validate`) и многократно, не боясь сдвинуть следующие планы.

use camera_contract::auto_exposure::{ExposureProduct, ProductReach};
use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso};
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::three_a::LowLightPriority;
use std::time::Duration;

use super::flicker::FlickerProtection;
use super::split::{Anchor, LowLightShutterState, Split, SplitLimits, next_low_light_state, split, split_with_policy};
use crate::command::UnsupportedThreeA;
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
        ShutterCapPolicy::StrictFrameDuration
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
