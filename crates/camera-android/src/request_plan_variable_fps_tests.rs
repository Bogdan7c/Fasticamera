use camera_contract::capabilities::FrameDuration;

use super::*;
use crate::request_plan::tests::{
    ae_range_60, auto_exposure, camx_60, continuous, controls, main_camera, plan_of, public_entries, sensor,
};

fn vendor_entries(plan: &RequestPlan) -> Vec<(VendorKey, VendorValue)> {
    plan.entries
        .iter()
        .filter_map(|entry| match entry {
            PlannedEntry::Vendor { key, value } => Some((*key, *value)),
            PlannedEntry::Public { .. } => None,
        })
        .collect()
}

#[test]
fn camx_override_keeps_nominal_frame_duration_for_short_shutter_and_vendor_auto() {
    let camera = main_camera();
    for exposure in [sensor(4, 100), auto_exposure()] {
        let plan = plan_of(camx_60(), &controls(exposure, continuous()), &camera).plan;
        assert_eq!(
            vendor_entries(&plan),
            vec![
                (VendorKey::DisableFpsLimits, VendorValue::Byte(1)),
                (VendorKey::OverrideSensorFrameDuration, VendorValue::Int64(16_666_667)),
            ]
        );
    }
}

#[test]
fn camx_override_stretches_with_long_auto_and_manual_shutter() {
    let camera = main_camera();
    for (ms, expected_ns) in [(50_u64, 50_000_000_i64), (500, 500_000_000)] {
        let plan = plan_of(camx_60(), &controls(sensor(ms, 800), continuous()), &camera).plan;
        assert_eq!(
            vendor_entries(&plan),
            vec![
                (VendorKey::DisableFpsLimits, VendorValue::Byte(1)),
                (VendorKey::OverrideSensorFrameDuration, VendorValue::Int64(expected_ns)),
            ]
        );
        assert_eq!(
            public_entries(&plan)["ACAMERA_SENSOR_FRAME_DURATION"],
            &EntryValue::Int64s(vec![expected_ns])
        );
        assert_eq!(
            public_entries(&plan)["ACAMERA_SENSOR_EXPOSURE_TIME"],
            &EntryValue::Int64s(vec![expected_ns])
        );
    }
}

#[test]
fn public_ae_range_stays_unchanged_while_sensor_frame_duration_stretches() {
    let camera = main_camera();
    let plan = plan_of(ae_range_60(), &controls(sensor(50, 800), continuous()), &camera).plan;
    let entries = public_entries(&plan);
    assert_eq!(
        entries["ACAMERA_CONTROL_AE_TARGET_FPS_RANGE"],
        &EntryValue::Int32s(vec![60, 60])
    );
    assert_eq!(
        entries["ACAMERA_SENSOR_FRAME_DURATION"],
        &EntryValue::Int64s(vec![50_000_000])
    );
    assert_eq!(
        entries["ACAMERA_SENSOR_EXPOSURE_TIME"],
        &EntryValue::Int64s(vec![50_000_000])
    );
    assert_eq!(plan_session_parameters(CaptureIntent::Preview, camx_60()), None);
    assert_eq!(
        plan_session_parameters(
            CaptureIntent::Preview,
            FrameRateMechanism::VendorSensorFrameDurationOverride {
                frame_duration: FrameDuration::from_nanos(50_000_000),
            }
        ),
        None
    );
}
