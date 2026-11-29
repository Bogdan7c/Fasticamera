//! Ручная экспозиция сценария `raw-series`: проверка пределов камеры, команда движку и сверка применённого.
//! Чистые функции без камеры: их числа проверяются тестами; сам цикл ожидания живёт в `scenario`.

use std::time::Duration;

use camera_contract::capabilities::ManualSensorRanges;
use camera_contract::control::{Control, ExposureTime, Iso, ManualControl};

use super::plan::ManualExposurePlan;

/// Команда ручной экспозиции для движка. Значения проверяет конструктор контракта.
pub fn manual_control_of(plan: ManualExposurePlan) -> Result<ManualControl, String> {
    let iso = Iso::new(plan.iso).map_err(|error| format!("manual.iso = {}: {error}", plan.iso))?;
    let exposure = ExposureTime::new(Duration::from_nanos(plan.exposure_ns))
        .map_err(|error| format!("manual.exposure_ns = {}: {error}", plan.exposure_ns))?;
    Ok(ManualControl {
        iso: Control::Manual(iso),
        shutter: Control::Manual(exposure),
        ..ManualControl::AUTOMATIC
    })
}

/// Укладывается ли заказ в пределы камеры; отказ называет заказ и предел цифрами.
pub fn check_within_device_limits(plan: ManualExposurePlan, ranges: ManualSensorRanges) -> Result<(), String> {
    let ManualSensorRanges::Supported { iso, exposure_time, .. } = ranges else {
        return Err("камера не поддерживает ручной сенсор (MANUAL_SENSOR): manual задать нельзя".to_owned());
    };
    if plan.iso < iso.min || plan.iso > iso.max {
        return Err(format!(
            "manual.iso = {} вне предела камеры {}..{}",
            plan.iso, iso.min, iso.max
        ));
    }
    let requested = Duration::from_nanos(plan.exposure_ns);
    if requested < exposure_time.shortest || requested > exposure_time.longest {
        return Err(format!(
            "manual.exposure_ns = {} вне предела камеры {}..{} нс",
            plan.exposure_ns,
            exposure_time.shortest.as_nanos(),
            exposure_time.longest.as_nanos()
        ));
    }
    Ok(())
}

/// Совпало ли применённое (по результату кадра) с заказанным в пределах допуска `tolerance_fraction`.
pub fn exposure_applied(
    plan: ManualExposurePlan,
    applied_exposure: Option<Duration>,
    applied_iso: Option<u32>,
    tolerance_fraction: f64,
) -> bool {
    let close = |requested: f64, applied: f64| {
        requested > 0.0 && ((applied - requested).abs() / requested) <= tolerance_fraction
    };
    match (applied_exposure, applied_iso) {
        (Some(exposure), Some(iso)) => {
            close(plan.exposure_ns as f64, exposure.as_nanos() as f64) && close(f64::from(plan.iso), f64::from(iso))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::capabilities::{ExposureTimeRange, FrameDuration, IsoRange};

    use super::*;

    const PLAN: ManualExposurePlan = ManualExposurePlan {
        iso: 100,
        exposure_ns: 8_333_333,
    };

    fn ranges() -> ManualSensorRanges {
        ManualSensorRanges::Supported {
            iso: IsoRange { min: 50, max: 6400 },
            exposure_time: ExposureTimeRange {
                shortest: Duration::from_micros(10),
                longest: Duration::from_millis(100),
            },
            max_frame_duration: FrameDuration::from_nanos(1_000_000_000),
        }
    }

    #[test]
    fn plan_inside_limits_passes_and_builds_manual_iso_and_shutter() {
        assert_eq!(check_within_device_limits(PLAN, ranges()), Ok(()));
        let control = manual_control_of(PLAN).expect("команда");
        assert!(matches!(control.iso, Control::Manual(_)));
        assert!(matches!(control.shutter, Control::Manual(_)));
    }

    #[test]
    fn out_of_limit_requests_are_refused_with_the_numbers() {
        let iso_error =
            check_within_device_limits(ManualExposurePlan { iso: 12_800, ..PLAN }, ranges()).expect_err("ISO");
        assert!(
            iso_error.contains("12800") && iso_error.contains("50..6400"),
            "{iso_error}"
        );
        let time_error = check_within_device_limits(
            ManualExposurePlan {
                exposure_ns: 500_000_000,
                ..PLAN
            },
            ranges(),
        )
        .expect_err("выдержка");
        assert!(
            time_error.contains("500000000") && time_error.contains("100000000"),
            "{time_error}"
        );
        let none = check_within_device_limits(PLAN, ManualSensorRanges::NotSupported).expect_err("нет ручного сенсора");
        assert!(none.contains("MANUAL_SENSOR"), "{none}");
    }

    #[test]
    fn applied_values_are_compared_within_tolerance() {
        let near = Some(Duration::from_nanos(8_400_000));
        assert!(exposure_applied(PLAN, near, Some(101), 0.05));
        assert!(
            !exposure_applied(PLAN, near, Some(200), 0.05),
            "ISO вдвое больше заказанного"
        );
        assert!(
            !exposure_applied(PLAN, Some(Duration::from_millis(16)), Some(100), 0.05),
            "выдержка вдвое длиннее"
        );
        assert!(
            !exposure_applied(PLAN, None, Some(100), 0.05),
            "нет результата кадра — не применено"
        );
    }
}
