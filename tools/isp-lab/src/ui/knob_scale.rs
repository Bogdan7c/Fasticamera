//! Раскладка ползунка ручки: позиция 0…1 ↔ значение ручки. Линейная и логарифмическая шкалы.
//!
//! Окно рисует ползунок по позиции 0…1, а число показывает через [`value_from_position`]: так логарифмическая
//! шкала работает одинаково для перетаскивания и для ввода числа с клавиатуры.

use lab_stages::{KnobScale, KnobSpec};

/// Позиция ползунка 0…1 для значения ручки (значение вне диапазона зажимается).
pub(super) fn position_from_value(spec: &KnobSpec, value: f64) -> f64 {
    let value = value.clamp(spec.min, spec.max);
    let position = match spec.scale {
        KnobScale::Linear => (value - spec.min) / (spec.max - spec.min),
        // Описание логарифмической ручки проверено `KnobSpec::validate`: min > 0.
        KnobScale::Logarithmic => (value / spec.min).ln() / (spec.max / spec.min).ln(),
    };
    position.clamp(0.0, 1.0)
}

/// Значение ручки для позиции ползунка 0…1 (позиция вне 0…1 зажимается; не число — умолчание ручки).
pub(super) fn value_from_position(spec: &KnobSpec, position: f64) -> f64 {
    if !position.is_finite() {
        return spec.default;
    }
    let position = position.clamp(0.0, 1.0);
    let value = match spec.scale {
        KnobScale::Linear => spec.min + position * (spec.max - spec.min),
        KnobScale::Logarithmic => spec.min * (spec.max / spec.min).powf(position),
    };
    // Ошибка округления не должна выводить значение за границы ручки: `set_knob` такое откажет.
    value.clamp(spec.min, spec.max)
}

#[cfg(test)]
mod tests {
    use lab_stages::{KnobId, KnobUnit};

    use super::*;

    const LINEAR: KnobSpec = KnobSpec {
        id: KnobId("weight"),
        title: "Вес",
        hint: "",
        unit: KnobUnit::Fraction,
        min: 0.0,
        max: 0.9,
        default: 0.5,
        scale: KnobScale::Linear,
    };

    const LOGARITHMIC: KnobSpec = KnobSpec {
        id: KnobId("threshold"),
        title: "Порог",
        hint: "",
        unit: KnobUnit::NoiseSigmas,
        min: 0.1,
        max: 10.0,
        default: 1.0,
        scale: KnobScale::Logarithmic,
    };

    #[test]
    fn linear_scale_maps_ends_and_middle() {
        assert_eq!(position_from_value(&LINEAR, 0.0), 0.0);
        assert_eq!(position_from_value(&LINEAR, 0.9), 1.0);
        assert!((position_from_value(&LINEAR, 0.45) - 0.5).abs() < 1e-12);
        assert!((value_from_position(&LINEAR, 0.5) - 0.45).abs() < 1e-12);
    }

    #[test]
    fn logarithmic_scale_gives_equal_steps_per_ratio() {
        // 0,1…10 — два порядка: середина ползунка — 1, а не 5,05.
        assert!((value_from_position(&LOGARITHMIC, 0.5) - 1.0).abs() < 1e-9);
        assert!((position_from_value(&LOGARITHMIC, 1.0) - 0.5).abs() < 1e-9);
        // Четверть ползунка — ровно половина порядка от нижней границы.
        assert!((value_from_position(&LOGARITHMIC, 0.25) - 0.1 * 10f64.sqrt()).abs() < 1e-9);
    }

    #[test]
    fn round_trip_returns_the_value_on_both_scales() {
        for spec in [LINEAR, LOGARITHMIC] {
            for step in 0..=20 {
                let value = spec.min + (spec.max - spec.min) * f64::from(step) / 20.0;
                let back = value_from_position(&spec, position_from_value(&spec, value));
                assert!(
                    (back - value).abs() <= 1e-9 * spec.max,
                    "{}: {value} → {back}",
                    spec.title
                );
            }
        }
    }

    #[test]
    fn results_never_leave_the_knob_range() {
        for spec in [LINEAR, LOGARITHMIC] {
            for position in [-5.0, 0.0, 1.0, 7.0] {
                let value = value_from_position(&spec, position);
                assert!(
                    spec.check(value).is_ok(),
                    "{}: позиция {position} → {value}",
                    spec.title
                );
            }
            assert_eq!(value_from_position(&spec, f64::NAN), spec.default);
            assert_eq!(position_from_value(&spec, spec.max * 100.0), 1.0);
        }
    }
}
