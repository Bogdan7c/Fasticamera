//! Потолок авто-выдержки видео ради резкости при движении (`MotionShutterCap`, решение владельца).
//!
//! Чистая функция над уже посчитанным делёжем «выдержка × ISO» ([`Split`]): ничего не хранит, поэтому её
//! безопасно звать и из `validate`, и многократно за кадр (как весь `plan`).
//!
//! # Как потолок «отпускается» в темноте — без состояния и без скачков
//! Пока света хватает, выдержка не длиннее потолка `C`, а ISO добирает остаток. Порог «света хватает» — это
//! ISO `G` (порог ISO низкосветовой политики, см. [`iso_ceiling_of`]): если нужное произведение `T` («с·ISO»)
//! требует ISO выше `G` при выдержке `C`, выдержка растёт так, чтобы ISO остался на `G`: `shutter = T / G`.
//! Итоговая допустимая выдержка `max(C, T / G)` непрерывна по `T` и растёт пропорционально недостатку света,
//! поэтому за кадр она сдвигается ровно на столько, на сколько сдвинулась сама сцена (потолок скачка не
//! добавляет). Выше предела кадра выдержку по-прежнему режет обычный делёж.
//!
//! # Защита от мерцания важнее потолка
//! Если человек включил защиту от мерцания, выдержка обязана быть кратна полупериоду сети. Он может быть
//! длиннее потолка (50 Гц: 10 мс против 1/120 с = 8,33 мс), поэтому нижняя граница потолка поднимается до
//! одного периода, а допустимая выдержка округляется вниз до кратной ему (иначе потолок молча снимал бы защиту).

use std::time::Duration;

use camera_contract::three_a::{LowLightPriority, MotionShutterCap};

use super::split::{Split, SplitLimits, iso_for};

/// Порог ISO «света хватает» для потолка: ISO низкосветовой политики `FrameRateFirst`, а при `ShutterFirst`
/// (у неё порога ISO нет) — тот же умолчательный порог, что и у `FrameRateFirst` (800).
pub(super) fn iso_ceiling_of(priority: LowLightPriority, limits: SplitLimits) -> u32 {
    let threshold = match priority {
        LowLightPriority::FrameRateFirst { iso_threshold } => iso_threshold,
        LowLightPriority::ShutterFirst => LowLightPriority::DEFAULT_ISO_THRESHOLD,
    };
    threshold.clamp(limits.iso_min, limits.iso_max).max(1)
}

/// Что известно о ситуации для применения потолка.
#[derive(Debug, Clone, Copy)]
pub(super) struct MotionCapContext {
    pub(super) cap: MotionShutterCap,
    /// Порог ISO «света хватает» ([`iso_ceiling_of`]).
    pub(super) iso_ceiling: u32,
    pub(super) flicker_period: Option<Duration>,
    /// Пределы, по которым считался делёж (диапазон ISO, минимальная выдержка, номинальный кадр).
    pub(super) limits: SplitLimits,
}

/// Подрезает выдержку делёжа под потолок; ISO доплачивает недостающее произведение.
///
/// Не трогает делёж, если потолка нет, выдержка уже в пределах потолка или она растянута сверх номинального
/// кадра (автоснижение FPS в темноте: там света и так не хватает).
pub(super) fn apply_motion_cap(divided: Split, requested_seconds_iso: f64, context: MotionCapContext) -> Split {
    let Some(cap) = context.cap.max_shutter() else {
        return divided;
    };
    let limits = context.limits;
    let extended_beyond_frame =
        !limits.nominal_frame_duration.is_zero() && divided.shutter > limits.nominal_frame_duration;
    if extended_beyond_frame {
        return divided;
    }
    // Нижняя граница потолка: сам потолок, но не короче минимальной выдержки камеры и (при защите от
    // мерцания) не короче одного периода, иначе кратная выдержка невозможна.
    let mut floor = cap.max(limits.shutter_shortest);
    if let Some(period) = context.flicker_period.filter(|period| !period.is_zero()) {
        floor = floor.max(period);
    }
    // Свет «отпускает» потолок: ISO остаётся на пороге, выдержка растёт пропорционально недостатку света.
    let released = seconds_to_duration(requested_seconds_iso / f64::from(context.iso_ceiling.max(1)));
    let mut allowed = floor.max(released);
    if let Some(period) = context.flicker_period.filter(|period| !period.is_zero()) {
        allowed = round_down_to_multiple(allowed, period);
    }
    if divided.shutter <= allowed {
        return divided;
    }
    Split {
        shutter: allowed,
        iso: iso_for(requested_seconds_iso, allowed, limits),
    }
}

/// Округление вниз до целого числа периодов (не менее одного: `allowed >= period` гарантирует нижняя граница).
fn round_down_to_multiple(value: Duration, period: Duration) -> Duration {
    let whole_periods = (value.as_nanos() / period.as_nanos()).max(1);
    period * u32::try_from(whole_periods).unwrap_or(u32::MAX)
}

fn seconds_to_duration(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or(if seconds > 0.0 { Duration::MAX } else { Duration::ZERO })
}
