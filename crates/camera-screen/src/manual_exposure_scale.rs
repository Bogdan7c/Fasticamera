//! Логарифмические шкалы выдержки и ISO в долях фотостопов (сессия 08e).
//!
//! Единица шкалы для `ui_kit::ruler::RulerControl<ContinuousLinear>` — **одна треть стопа (`1/3 EV`)**:
//! * физический якорь выдержки — `1 с` (`0.0` на шкале = `1 с`, `-3.0` = `0.5 с`, `-18.0` = `1/64 с`);
//! * физический якорь ISO — `ISO 100` (`0.0` на шкале = `100`, `+3.0` = `200`, `+18.0` = `6400`).
//!
//! При смене камер (`.6 ↔ 1 ↔ фронт`) якорь остаётся единым, меняются только границы [`LinearLimits`],
//! поэтому крупная риска всегда падает ровно на целый фотостоп (`major_every_steps = 3`), а линейка не
//! прыгает относительно меток.

use std::time::Duration;

use camera_contract::control::{ExposureTime, Iso};
use ui_kit::value::LinearLimits;

use crate::manual_exposure_facts::ManualExposureRanges;

/// Сколько делений шкалы приходится на один полный фотостоп (удвоение выдержки или ISO).
pub const THIRD_STOPS_PER_EV: f64 = 3.0;

/// Сколько мелких шагов приходится на одну крупную риску (ровно 1 стоп).
pub const MAJOR_TICK_EVERY_THIRD_STOPS: u32 = 3;

/// Опорная длительность выдержки для `0.0` на шкале (`1 с` в наносекундах).
const SHUTTER_ANCHOR_NANOS: f64 = 1_000_000_000.0;

/// Опорное значение ISO для `0.0` на шкале.
const ISO_ANCHOR_VALUE: f64 = 100.0;

/// Минимальный безопасный размах в `1/3`-стопах, чтобы `LinearLimits` всегда имел `min < max`.
const MIN_SCALE_SPAN_THIRD_STOPS: f64 = 1e-4;

/// Запасные пределы, если камера не сообщила рабочий диапазон ручного сенсора.
pub fn fallback_shutter_limits() -> LinearLimits {
    LinearLimits { min: -39.0, max: 0.0 }
}

/// Запасные пределы ISO до первого снимка возможностей камеры.
pub fn fallback_iso_limits() -> LinearLimits {
    LinearLimits { min: 0.0, max: 18.0 }
}

/// Переводит выдержку в координаты шкалы (`1/3`-стопы относительно `1 с`).
pub fn shutter_to_third_stops(exposure: ExposureTime) -> f64 {
    let nanos = exposure.duration().as_nanos() as f64;
    if !nanos.is_finite() || nanos <= 0.0 {
        return 0.0;
    }
    THIRD_STOPS_PER_EV * (nanos / SHUTTER_ANCHOR_NANOS).log2()
}

/// Переводит координату шкалы (`1/3`-стопы относительно `1 с`) в выдержку, зажимая в `ranges`.
pub fn third_stops_to_shutter(third_stops: f64, ranges: ManualExposureRanges) -> ExposureTime {
    if !third_stops.is_finite() {
        return ranges.min_shutter;
    }
    let nanos = (SHUTTER_ANCHOR_NANOS * (third_stops / THIRD_STOPS_PER_EV).exp2()).round();
    if !nanos.is_finite() || nanos <= 0.0 {
        return ranges.min_shutter;
    }
    let clamped_u64 = nanos.clamp(1.0, u64::MAX as f64) as u64;
    let Ok(candidate) = ExposureTime::new(Duration::from_nanos(clamped_u64)) else {
        return ranges.min_shutter;
    };
    ranges.clamp_shutter(candidate)
}

/// Переводит ISO в координаты шкалы (`1/3`-стопы относительно `ISO 100`).
pub fn iso_to_third_stops(iso: Iso) -> f64 {
    let value = f64::from(iso.value());
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    THIRD_STOPS_PER_EV * (value / ISO_ANCHOR_VALUE).log2()
}

/// Переводит координату шкалы (`1/3`-стопы относительно `ISO 100`) в целое ISO в пределах `ranges`.
pub fn third_stops_to_iso(third_stops: f64, ranges: ManualExposureRanges) -> Iso {
    if !third_stops.is_finite() {
        return ranges.min_iso;
    }
    let raw = (ISO_ANCHOR_VALUE * (third_stops / THIRD_STOPS_PER_EV).exp2()).round();
    if !raw.is_finite() || raw < 1.0 {
        return ranges.min_iso;
    }
    let clamped_u32 = raw.clamp(1.0, f64::from(u32::MAX)) as u32;
    let Ok(candidate) = Iso::new(clamped_u32) else {
        return ranges.min_iso;
    };
    ranges.clamp_iso(candidate)
}

/// Пределы шкалы выдержки для `RulerControl`: `None`, если диапазон вырожден (`min >= max`) или не конечен.
pub fn shutter_limits_of(ranges: ManualExposureRanges) -> Option<LinearLimits> {
    if !ranges.has_shutter_span() {
        return None;
    }
    let min = shutter_to_third_stops(ranges.min_shutter);
    let max = shutter_to_third_stops(ranges.max_shutter);
    safe_linear_limits(min, max)
}

/// Пределы шкалы ISO для `RulerControl`: `None`, если диапазон вырожден (`min >= max`) или не конечен.
pub fn iso_limits_of(ranges: ManualExposureRanges) -> Option<LinearLimits> {
    if !ranges.has_iso_span() {
        return None;
    }
    let min = iso_to_third_stops(ranges.min_iso);
    let max = iso_to_third_stops(ranges.max_iso);
    safe_linear_limits(min, max)
}

fn safe_linear_limits(min: f64, max: f64) -> Option<LinearLimits> {
    if !(min.is_finite() && max.is_finite() && max - min >= MIN_SCALE_SPAN_THIRD_STOPS) {
        return None;
    }
    Some(LinearLimits { min, max })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shutter_ns(ns: u64) -> ExposureTime {
        ExposureTime::new(Duration::from_nanos(ns)).expect("выдержка")
    }

    fn iso(val: u32) -> Iso {
        Iso::new(val).expect("ISO")
    }

    fn back_ranges() -> ManualExposureRanges {
        ManualExposureRanges {
            min_shutter: shutter_ns(100_000),       // 1/10000 с
            max_shutter: shutter_ns(1_000_000_000), // 1 с
            min_iso: iso(100),
            max_iso: iso(6_400),
        }
    }

    #[test]
    fn shutter_scale_roundtrips_extremes_and_middle_stops() {
        let ranges = back_ranges();
        let limits = shutter_limits_of(ranges).expect("валидный диапазон");
        assert!((limits.max - 0.0).abs() < 1e-9, "1 с — это 0.0 на шкале");
        assert!(limits.min < -39.0, "1/10000 с — около -39.86 третей стопа");

        for sample in [
            shutter_ns(100_000),
            shutter_ns(1_000_000),
            shutter_ns(16_666_667),
            shutter_ns(50_000_000),
            shutter_ns(500_000_000),
            shutter_ns(1_000_000_000),
        ] {
            let pos = shutter_to_third_stops(sample);
            let back = third_stops_to_shutter(pos, ranges);
            let rel_err = (back.duration().as_nanos() as f64 - sample.duration().as_nanos() as f64).abs()
                / sample.duration().as_nanos() as f64;
            assert!(rel_err < 1e-5, "roundtrip {sample:?} → {back:?}");
        }
        // Нано-края и нечисло не ломают и не делят на 0.
        assert_eq!(third_stops_to_shutter(f64::NAN, ranges), ranges.min_shutter);
        assert_eq!(third_stops_to_shutter(100.0, ranges), ranges.max_shutter);
        assert_eq!(third_stops_to_shutter(-100.0, ranges), ranges.min_shutter);
    }

    #[test]
    fn iso_scale_roundtrips_and_handles_narrow_front_range() {
        let back = back_ranges();
        let limits = iso_limits_of(back).expect("пределы ISO");
        assert!((limits.min - 0.0).abs() < 1e-9);
        assert!((limits.max - 18.0).abs() < 1e-9, "100..6400 = 6 стопов = 18 третей");

        for val in [100, 200, 400, 800, 1600, 3200, 6400] {
            let pos = iso_to_third_stops(iso(val));
            assert_eq!(third_stops_to_iso(pos, back), iso(val));
        }

        // Узкий диапазон фронтальной камеры (например, ISO 100..1600 и короткая выдержка).
        let narrow = ManualExposureRanges {
            min_shutter: shutter_ns(10_000_000),
            max_shutter: shutter_ns(20_000_000),
            min_iso: iso(100),
            max_iso: iso(101),
        };
        assert!(shutter_limits_of(narrow).is_some());
        assert!(iso_limits_of(narrow).is_some());

        // Вырожденный диапазон (`min == max`) безопасно возвращает `None`, без паники.
        let degenerate = ManualExposureRanges {
            min_shutter: shutter_ns(16_000_000),
            max_shutter: shutter_ns(16_000_000),
            min_iso: iso(400),
            max_iso: iso(400),
        };
        assert_eq!(shutter_limits_of(degenerate), None);
        assert_eq!(iso_limits_of(degenerate), None);
    }
}
