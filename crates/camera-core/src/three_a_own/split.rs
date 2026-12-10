//! Делёж «выдержка × ISO»: как набрать нужное произведение в пределах камеры.
//!
//! Чистая функция без обращений к состоянию: вход — нужное произведение, что закреплено
//! пользователем, пределы, период мерцания и политика темноты; выход — выдержка и ISO. Правила:
//! * при `ShutterFirst` или в пределах номинального кадра сначала тянем выдержку, ISO — остаток;
//! * при `FrameRateFirst { iso_threshold }` в фото-режиме сначала держим номинальные к/с
//!   (поднимая ISO до `iso_threshold`), а в темноте удлиняем выдержку до потолка с рук
//!   (с гистерезисом, чтобы частота не «болталась» на границе освещённости);
//! * при защите от мерцания выдержка, если она не короче периода `p`, округляется **вниз** до
//!   кратной `p`, а недостачу доплачивает ISO;
//! * что не влезло в пределы — не скрываем: считает вызывающий по результату (нехватка в EV).

use std::time::Duration;

use camera_contract::three_a::LowLightPriority;

/// Текущее состояние гистерезиса на границе «номинальные к/с ↔ длинная выдержка».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum LowLightShutterState {
    /// Держим выдержку не длиннее номинальной длительности кадра (например `60 к/с`).
    #[default]
    FastFrameRate,
    /// В темноте: разрешено растяжение выдержки сверх номинального кадра вплоть до `shutter_cap`.
    ExtendedShutter,
}

/// Пределы, внутри которых делим.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SplitLimits {
    pub(crate) iso_min: u32,
    pub(crate) iso_max: u32,
    pub(crate) shutter_shortest: Duration,
    /// Самая длинная допустимая выдержка в этом режиме (`min(у камеры, потолок режима)`).
    pub(crate) shutter_cap: Duration,
    /// Номинальная длительность кадра потока (`16,67 мс` на 60 к/с); `Duration::ZERO`, если
    /// отдельного быстрого порога к/с нет.
    pub(crate) nominal_frame_duration: Duration,
}

/// Что закреплено пользователем (уже приведённое к пределам камеры).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchor {
    /// Ничего: делим свободно.
    Free,
    /// ISO закреплён, выдержку подбираем.
    Iso(u32),
    /// Выдержка закреплена, подбираем ISO.
    Shutter(Duration),
}

/// Итог дележа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Split {
    pub(crate) shutter: Duration,
    pub(crate) iso: u32,
}

impl Split {
    /// Произведение «выдержка × ISO», с·ISO.
    pub(crate) fn product_seconds_iso(self) -> f64 {
        self.shutter.as_secs_f64() * f64::from(self.iso)
    }
}

/// Вычисляет состояние гистерезиса для желаемого произведения `requested_seconds_iso`.
pub(crate) fn next_low_light_state(
    current: LowLightShutterState,
    requested_seconds_iso: f64,
    limits: SplitLimits,
    flicker_period: Option<Duration>,
    priority: LowLightPriority,
    hysteresis_ev: f32,
) -> LowLightShutterState {
    if !can_extend_shutter(limits) {
        return LowLightShutterState::FastFrameRate;
    }
    let fast_cap = fast_shutter_cap(limits, flicker_period);
    let pivot_iso = pivot_iso_for(limits, priority);
    let hysteresis = f64::from(hysteresis_ev.max(0.0));

    let (enter_product, exit_product) = match first_extended_flicker_step(fast_cap, limits, flicker_period) {
        Some(next_step) => {
            // При защите от мерцания между `fast_cap` и `next_step` промежуточных ступеней нет:
            // центрируем полосу гистерезиса вокруг `next_step × pivot_iso`, чтобы возврат и вход
            // не вызывали прыжка на соседнюю ступень частоты.
            let boundary = next_step.as_secs_f64() * f64::from(pivot_iso);
            let half_band = (hysteresis * 0.5).exp2();
            (boundary * half_band, boundary / half_band)
        }
        None if matches!(flicker_period, Some(period) if !period.is_zero() && limits.shutter_cap >= period) => {
            // Ни одна следующая кратная ступень мерцания не помещается в `shutter_cap`.
            return LowLightShutterState::FastFrameRate;
        }
        None => {
            // Без ступеней мерцания выдержка в `ExtendedShutter` растёт непрерывно от `fast_cap`,
            // поэтому на выходе `exit_product = fast_cap × pivot_iso` переход абсолютно гладкий.
            let exit_product = fast_cap.as_secs_f64() * f64::from(pivot_iso);
            (exit_product * hysteresis.exp2(), exit_product)
        }
    };

    match current {
        LowLightShutterState::FastFrameRate => {
            if requested_seconds_iso > enter_product {
                LowLightShutterState::ExtendedShutter
            } else {
                LowLightShutterState::FastFrameRate
            }
        }
        LowLightShutterState::ExtendedShutter => {
            if requested_seconds_iso <= exit_product {
                LowLightShutterState::FastFrameRate
            } else {
                LowLightShutterState::ExtendedShutter
            }
        }
    }
}

/// Разделить `requested_seconds_iso` (> 0, конечное) на выдержку и ISO (без отдельного быстрого порога).
pub(crate) fn split(
    requested_seconds_iso: f64,
    anchor: Anchor,
    limits: SplitLimits,
    flicker_period: Option<Duration>,
) -> Split {
    split_with_policy(
        requested_seconds_iso,
        anchor,
        SplitLimits {
            nominal_frame_duration: Duration::ZERO,
            ..limits
        },
        flicker_period,
        LowLightPriority::ShutterFirst,
        LowLightShutterState::ExtendedShutter,
    )
}

/// Разделить `requested_seconds_iso` с учётом политики темноты и состояния гистерезиса.
pub(crate) fn split_with_policy(
    requested_seconds_iso: f64,
    anchor: Anchor,
    limits: SplitLimits,
    flicker_period: Option<Duration>,
    priority: LowLightPriority,
    state: LowLightShutterState,
) -> Split {
    match anchor {
        Anchor::Free => split_free(requested_seconds_iso, limits, flicker_period, priority, state),
        Anchor::Iso(iso) => {
            let iso = iso.clamp(limits.iso_min, limits.iso_max);
            let wanted = seconds_to_duration(requested_seconds_iso / f64::from(iso.max(1)));
            Split {
                // ISO закреплён и не может доплатить: ближайшая кратная даёт наименьшую ошибку.
                shutter: shutter_for(wanted, limits, flicker_period, PeriodRounding::Nearest),
                iso,
            }
        }
        Anchor::Shutter(shutter) => Split {
            shutter,
            iso: iso_for(requested_seconds_iso, shutter, limits),
        },
    }
}

fn split_free(
    requested_seconds_iso: f64,
    limits: SplitLimits,
    flicker_period: Option<Duration>,
    priority: LowLightPriority,
    state: LowLightShutterState,
) -> Split {
    if !can_extend_shutter(limits) || state == LowLightShutterState::FastFrameRate {
        let fast_limits = if can_extend_shutter(limits) {
            SplitLimits {
                shutter_cap: limits.nominal_frame_duration,
                ..limits
            }
        } else {
            limits
        };
        // Внутри быстрого диапазона (или в видео): тянем выдержку до `fast_limits.shutter_cap`,
        // остальное доплачивает ISO.
        let wanted = seconds_to_duration(requested_seconds_iso / f64::from(fast_limits.iso_min.max(1)));
        let shutter = shutter_for(wanted, fast_limits, flicker_period, PeriodRounding::Down);
        return Split {
            shutter,
            iso: iso_for(requested_seconds_iso, shutter, fast_limits),
        };
    }

    // Расширенный режим темноты (`ExtendedShutter`): откладываем растяжение кадра до `pivot_iso`,
    // затем удлиняем выдержку вплоть до `limits.shutter_cap`, а сверх него добираем ISO.
    let pivot_iso = pivot_iso_for(limits, priority);
    let wanted = seconds_to_duration(requested_seconds_iso / f64::from(pivot_iso));
    let mut shutter = shutter_for(wanted, limits, flicker_period, PeriodRounding::Down);
    let min_extended_shutter =
        first_extended_flicker_step(fast_shutter_cap(limits, flicker_period), limits, flicker_period)
            .unwrap_or_else(|| limits.nominal_frame_duration.min(limits.shutter_cap));
    shutter = shutter
        .max(min_extended_shutter)
        .min(limits.shutter_cap.max(limits.shutter_shortest));
    Split {
        shutter,
        iso: iso_for(requested_seconds_iso, shutter, limits),
    }
}

fn can_extend_shutter(limits: SplitLimits) -> bool {
    !limits.nominal_frame_duration.is_zero() && limits.shutter_cap > limits.nominal_frame_duration
}

fn pivot_iso_for(limits: SplitLimits, priority: LowLightPriority) -> u32 {
    match priority {
        LowLightPriority::FrameRateFirst { iso_threshold } => {
            iso_threshold.clamp(limits.iso_min, limits.iso_max).max(1)
        }
        LowLightPriority::ShutterFirst => limits.iso_min.max(1),
    }
}

fn fast_shutter_cap(limits: SplitLimits, flicker_period: Option<Duration>) -> Duration {
    let fast_limits = SplitLimits {
        shutter_cap: limits.nominal_frame_duration.min(limits.shutter_cap),
        ..limits
    };
    shutter_for(
        fast_limits.shutter_cap,
        fast_limits,
        flicker_period,
        PeriodRounding::Down,
    )
}

fn first_extended_flicker_step(
    fast_cap: Duration,
    limits: SplitLimits,
    flicker_period: Option<Duration>,
) -> Option<Duration> {
    let period = flicker_period.filter(|period| !period.is_zero() && limits.shutter_cap >= *period)?;
    let fast_periods = fast_cap.as_nanos() / period.as_nanos();
    let next_step = period * u32::try_from(fast_periods + 1).unwrap_or(u32::MAX);
    (next_step <= limits.shutter_cap).then_some(next_step)
}

/// Как округлять выдержку до кратной периоду мерцания.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeriodRounding {
    /// Вниз: ISO потом доплатит недостачу (свободный делёж).
    Down,
    /// К ближайшей (но не выше предела): доплатить некому, ошибка должна быть минимальной.
    Nearest,
}

/// Выдержка для желаемой `wanted`: кратность периоду мерцания либо просто пределы.
fn shutter_for(
    wanted: Duration,
    limits: SplitLimits,
    flicker_period: Option<Duration>,
    rounding: PeriodRounding,
) -> Duration {
    match flicker_period {
        // Кратность возможна, только если период влезает и в желаемое, и в предел.
        Some(period) if !period.is_zero() && wanted >= period && limits.shutter_cap >= period => {
            let usable = wanted.min(limits.shutter_cap);
            let floor_periods = usable.as_nanos() / period.as_nanos();
            let nearest_periods = (wanted.as_nanos() + period.as_nanos() / 2) / period.as_nanos();
            // Ближайшая кратная выше предела кадра недопустима — тогда вниз от предела.
            let whole_periods = match rounding {
                PeriodRounding::Down => floor_periods,
                PeriodRounding::Nearest if nearest_periods * period.as_nanos() <= limits.shutter_cap.as_nanos() => {
                    nearest_periods
                }
                PeriodRounding::Nearest => floor_periods,
            };
            // `whole_periods >= 1`, потому что `usable >= period`; в `u32` влезает с запасом
            // (период — не меньше миллисекунды, предел выдержки — секунды).
            period * u32::try_from(whole_periods).unwrap_or(u32::MAX)
        }
        _ => wanted.clamp(limits.shutter_shortest, limits.shutter_cap.max(limits.shutter_shortest)),
    }
}

/// ISO, доплачивающий недостающее произведение при уже выбранной выдержке.
pub(super) fn iso_for(requested_seconds_iso: f64, shutter: Duration, limits: SplitLimits) -> u32 {
    let exact = requested_seconds_iso / shutter.as_secs_f64().max(f64::MIN_POSITIVE);
    // `as` насыщает: слишком большое число станет `u32::MAX`, NaN — 0; `clamp` вернёт в границы.
    let rounded = exact.round() as u32;
    rounded.clamp(limits.iso_min, limits.iso_max)
}

/// Секунды → `Duration` без паники на бесконечности и мусоре.
fn seconds_to_duration(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or(if seconds > 0.0 { Duration::MAX } else { Duration::ZERO })
}
