//! Общие пределы ручной экспозиции: диапазоны камеры, предел длительностью кадра и поправки
//! «значение подтянуто». Один источник правды для вендорского AE и нашего (`three_a_own`):
//! полностью ручной план у обоих **обязан** быть одним и тем же, иначе переключатель A/B
//! композиции менял бы ручную съёмку.

use camera_contract::auto_exposure::ProductReach;
use camera_contract::capabilities::{
    CameraCapabilities, ExposureTimeRange, FrameDuration, IsoRange, ManualSensorRanges,
};
use camera_contract::control::{CaptureIntent, ExposureTime, Iso};
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::three_a::ThreeAProfile;
use std::time::Duration;

use crate::command::UnsupportedThreeA;
use crate::exposure_provenance::ExposureProvenance;
use crate::request_controls::ExposurePlan;
use crate::three_a_control::{ExposureDecision, ThreeAContext};
use crate::three_a_status::{AdjustmentReason, ControlAdjustment, ControlParameter};

/// Потолок ручной выдержки живого фото-видоискателя по умолчанию: 1 с, чтобы превью не замирало
/// на десятки секунд при случайном сдвиге.
pub(crate) const DEFAULT_MANUAL_PREVIEW_SHUTTER_CAP: Duration = Duration::from_secs(1);

/// Политика потолка выдержки для текущего режима съёмки (сессия 08d).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShutterCapPolicy {
    /// Жёсткий потолок длительностью кадра потока (видео, тёплая камера, предвспышка).
    StrictFrameDuration,
    /// Видео с включённым `Auto Low Light FPS`: номинальная длительность кадра может растягиваться до `floor_frame_duration`.
    VideoAutoLowLight { floor_frame_duration: Duration },
    /// Авто-фото: в темноте разрешено растяжение кадра до потолка выдержки с рук.
    PhotoAuto { handheld_cap: Duration },
    /// Ручное фото (или закреплённая выдержка полуавтомата): разрешена длинная выдержка
    /// до потолка живого превью (или полного диапазона при выборе такого предела).
    PhotoManual { preview_cap: Duration },
}

/// Запрещено ли текущему контексту опускать частоту ниже номинальной длительности кадра (видео).
pub(crate) fn is_video_locked(context: &ThreeAContext<'_>) -> bool {
    context.capture_intent == CaptureIntent::VideoRecord || context.intent.profile == ThreeAProfile::Video
}

/// Диапазоны ручного сенсора камеры; `None` — камера ручного сенсора не умеет.
pub(crate) fn manual_sensor_ranges(capabilities: &CameraCapabilities) -> Option<(IsoRange, ExposureTimeRange)> {
    match capabilities.manual_sensor {
        ManualSensorRanges::Supported { iso, exposure_time, .. } => Some((iso, exposure_time)),
        ManualSensorRanges::NotSupported => None,
    }
}

/// Действующие диапазоны ISO и выдержки для ручной съёмки в текущем потоке и профиле 3A.
/// Единственный источник правды для движка (`limit_manual_shutter`) и шкал интерфейса:
/// в видео потолок выдержки равен длительности кадра, в фото — потолку превью (`photo_manual_max_shutter`).
pub fn usable_manual_exposure_ranges(
    capabilities: &CameraCapabilities,
    stream_frame_duration: FrameDuration,
    profile: ThreeAProfile,
    photo_manual_max_shutter: Duration,
) -> Option<(IsoRange, ExposureTimeRange)> {
    let (iso_range, shutter_range) = manual_sensor_ranges(capabilities)?;
    let policy = if profile == ThreeAProfile::Video {
        ShutterCapPolicy::StrictFrameDuration
    } else {
        ShutterCapPolicy::PhotoManual {
            preview_cap: photo_manual_max_shutter,
        }
    };
    let longest = longest_usable_shutter(shutter_range, stream_frame_duration, policy);
    Some((
        iso_range,
        ExposureTimeRange {
            shortest: shutter_range.shortest,
            longest: longest.max(shutter_range.shortest),
        },
    ))
}

/// Обе величины вручную: ISO и выдержка внутри диапазона камеры, с политикой потолка по режиму.
pub(crate) fn plan_manual_sensor(
    context: &ThreeAContext<'_>,
    iso: Iso,
    shutter: ExposureTime,
    manual_preview_cap: Duration,
) -> Result<ExposureDecision, UnsupportedThreeA> {
    let Some((iso_range, shutter_range)) = manual_sensor_ranges(context.capabilities) else {
        return Err(UnsupportedThreeA::ManualSensor);
    };
    let policy = if is_video_locked(context) {
        ShutterCapPolicy::StrictFrameDuration
    } else {
        ShutterCapPolicy::PhotoManual {
            preview_cap: manual_preview_cap,
        }
    };
    let mut adjustments = Vec::new();
    let applied_iso = limit_manual_iso(iso, iso_range, &mut adjustments);
    let applied_shutter = limit_manual_shutter(
        shutter,
        shutter_range,
        context.stream_frame_duration,
        policy,
        &mut adjustments,
    );
    // Компенсация при полностью ручной экспозиции не действует — говорим об этом явно.
    let bias_ev = f64::from(context.intent.controls.exposure_bias.ev());
    if bias_ev != 0.0 {
        adjustments.push(ControlAdjustment {
            parameter: ControlParameter::ExposureBias,
            requested: bias_ev,
            applied: 0.0,
            reason: AdjustmentReason::IgnoredWhileExposureFullyManual,
        });
    }
    // Нулевые границы диапазона — нелепые характеристики камеры, а не ошибка пользователя.
    let (Ok(applied_iso), Ok(applied_shutter)) = (Iso::new(applied_iso), ExposureTime::new(applied_shutter)) else {
        return Err(UnsupportedThreeA::ManualSensor);
    };
    Ok(ExposureDecision {
        plan: ExposurePlan::Sensor {
            exposure_time: applied_shutter,
            iso: applied_iso,
        },
        // Обе величины вручную: экспозиция не отсчитана от цели, компенсация к ней не применялась.
        stamp: ExposureStamp::Explicit,
        adjustments,
        reach: ProductReach::Unbounded,
        provenance: ExposureProvenance::MANUAL_BOTH,
    })
}

/// ISO внутри диапазона камеры; подтянутое значение записано в `adjustments`.
pub(crate) fn limit_manual_iso(iso: Iso, range: IsoRange, adjustments: &mut Vec<ControlAdjustment>) -> u32 {
    clamp_with_note(
        iso.value(),
        range.min,
        range.max,
        ControlParameter::Iso,
        f64::from,
        adjustments,
    )
}

/// Ручная выдержка внутри диапазона камеры и потолка режима `policy`; каждая подтяжка
/// записана в `adjustments` со своей причиной.
pub(crate) fn limit_manual_shutter(
    shutter: ExposureTime,
    range: ExposureTimeRange,
    stream_frame_duration: FrameDuration,
    policy: ShutterCapPolicy,
    adjustments: &mut Vec<ControlAdjustment>,
) -> Duration {
    let mut applied_shutter = clamp_with_note(
        shutter.duration(),
        range.shortest,
        range.longest,
        ControlParameter::Shutter,
        |value| value.as_nanos() as f64,
        adjustments,
    );
    let upper_cap = match policy {
        ShutterCapPolicy::StrictFrameDuration => frame_limit(stream_frame_duration, range.shortest)
            .map(|limit| (limit, AdjustmentReason::LimitedByFrameDuration)),
        ShutterCapPolicy::VideoAutoLowLight { floor_frame_duration } => {
            let cap = frame_limit(stream_frame_duration, range.shortest)
                .map_or(floor_frame_duration, |nominal| nominal.max(floor_frame_duration));
            (cap >= range.shortest && !cap.is_zero()).then_some((cap, AdjustmentReason::LimitedByFrameDuration))
        }
        ShutterCapPolicy::PhotoAuto { handheld_cap } => {
            let cap = frame_limit(stream_frame_duration, range.shortest)
                .map_or(handheld_cap, |frame| frame.max(handheld_cap));
            (cap >= range.shortest && !cap.is_zero()).then_some((cap, AdjustmentReason::LimitedByPreviewShutterCap))
        }
        ShutterCapPolicy::PhotoManual { preview_cap } => (preview_cap >= range.shortest && !preview_cap.is_zero())
            .then_some((preview_cap, AdjustmentReason::LimitedByPreviewShutterCap)),
    };
    if let Some((limit, reason)) = upper_cap.filter(|(limit, _)| applied_shutter > *limit) {
        adjustments.push(ControlAdjustment {
            parameter: ControlParameter::Shutter,
            requested: shutter.duration().as_nanos() as f64,
            applied: limit.as_nanos() as f64,
            reason,
        });
        applied_shutter = limit;
    }
    applied_shutter
}

/// Самая длинная выдержка, которую можно просить на этом потоке при политике `policy`.
pub(crate) fn longest_usable_shutter(
    range: ExposureTimeRange,
    stream_frame_duration: FrameDuration,
    policy: ShutterCapPolicy,
) -> Duration {
    let cap = match policy {
        ShutterCapPolicy::StrictFrameDuration => frame_limit(stream_frame_duration, range.shortest),
        ShutterCapPolicy::VideoAutoLowLight { floor_frame_duration } => {
            let candidate = frame_limit(stream_frame_duration, range.shortest)
                .map_or(floor_frame_duration, |nominal| nominal.max(floor_frame_duration));
            (candidate >= range.shortest && !candidate.is_zero()).then_some(candidate)
        }
        ShutterCapPolicy::PhotoAuto { handheld_cap } => {
            let candidate = frame_limit(stream_frame_duration, range.shortest)
                .map_or(handheld_cap, |frame| frame.max(handheld_cap));
            (candidate >= range.shortest && !candidate.is_zero()).then_some(candidate)
        }
        ShutterCapPolicy::PhotoManual { preview_cap } => {
            (preview_cap >= range.shortest && !preview_cap.is_zero()).then_some(preview_cap)
        }
    };
    cap.map_or(range.longest, |limit| limit.min(range.longest))
}

/// Предел выдержки по длительности кадра; `None`, если кадр нулевой (HAL не ограничил) или
/// короче минимальной выдержки камеры (предел бессмыслен).
pub(crate) fn frame_limit(frame: FrameDuration, shortest: Duration) -> Option<Duration> {
    let limit = frame.as_duration();
    (limit >= shortest && !limit.is_zero()).then_some(limit)
}

/// Подтянуть значение к диапазону; если подтянули — записать, что и почему.
pub(crate) fn clamp_with_note<T: PartialOrd + Copy>(
    value: T,
    min: T,
    max: T,
    parameter: ControlParameter,
    to_number: impl Fn(T) -> f64,
    adjustments: &mut Vec<ControlAdjustment>,
) -> T {
    let (applied, reason) = if value < min {
        (min, AdjustmentReason::BelowCameraRange)
    } else if value > max {
        (max, AdjustmentReason::AboveCameraRange)
    } else {
        return value;
    };
    adjustments.push(ControlAdjustment {
        parameter,
        requested: to_number(value),
        applied: to_number(applied),
        reason,
    });
    applied
}
