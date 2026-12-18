//! Тесты датчиков сцены: отсчёт, запрос, подписка и подставной источник.

use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use super::fake::FakeSceneSensorSource;
use super::*;
use crate::sensor_ring::RingPushOutcome;

fn at(time_ns: i64) -> BoottimeNanos {
    BoottimeNanos::from_nanos(time_ns)
}

fn rate(hertz: u32) -> SensorRate {
    SensorRate::new(NonZeroU32::new(hertz).expect("частота"))
}

fn platform_info(string_type: &str) -> SensorPlatformInfo {
    SensorPlatformInfo {
        name: "тестовый датчик".to_owned(),
        vendor: "test".to_owned(),
        type_code: 33_171_055,
        string_type: string_type.to_owned(),
        handle: Some(7),
        is_wake_up: false,
        version: PlatformValue::NotExposedByNdk,
        resolution: 0.5,
        max_range: PlatformValue::NotExposedByNdk,
        min_delay_us: 0,
        max_delay_us: PlatformValue::NotExposedByNdk,
        reporting_mode: SensorReportingMode::OnChange,
        fifo_max_events: -1,
        fifo_reserved_events: -1,
    }
}

fn vendor(string_type: &str) -> RawSensorKind {
    RawSensorKind::Vendor {
        string_type: string_type.to_owned(),
    }
}

fn accelerometer_request() -> RawSensorRequest {
    RawSensorRequest::continuous(RawSensorKind::Accelerometer, rate(400), Duration::from_secs(5))
}

#[test]
fn a_sample_keeps_exactly_the_written_values_and_zeroes_the_tail() {
    let uncalibrated = RawSensorSample::from_values(at(5), &[0.1, 0.2, 0.3, 0.01, 0.02, 0.03]);
    assert_eq!(uncalibrated.values(), &[0.1, 0.2, 0.3, 0.01, 0.02, 0.03]);
    let vendor_event = RawSensorSample::from_values(at(6), &[1.0; 20]);
    assert_eq!(vendor_event.values().len(), RAW_SENSOR_MAX_VALUES);
    let empty = RawSensorSample::from_values(at(7), &[]);
    assert!(empty.values().is_empty());
}

#[test]
fn a_sample_with_non_finite_value_is_rejected_by_the_ring_and_counted() {
    let ring = Arc::new(SampleRing::new(NonZeroUsize::new(8).expect("ёмкость")));
    assert_eq!(
        ring.push(RawSensorSample::from_values(at(1), &[1.0, 2.0, 3.0])),
        RingPushOutcome::Stored
    );
    let with_nan = RawSensorSample::from_values(at(2), &[1.0, f32::NAN, 3.0, 0.0, 0.0, 0.0]);
    assert_eq!(ring.push(with_nan), RingPushOutcome::RejectedNonFinite);
    let with_infinity = RawSensorSample::from_values(at(3), &[f32::INFINITY]);
    assert_eq!(ring.push(with_infinity), RingPushOutcome::RejectedNonFinite);
    assert_eq!(ring.stats().rejected_non_finite, 2);
    assert_eq!(ring.stats().stored, 1);
    // Нули неиспользуемого хвоста не мешают: отсчёт из трёх значений конечен.
    assert_eq!(
        ring.push(RawSensorSample::from_values(at(4), &[0.0, 0.0, 0.0])),
        RingPushOutcome::Stored
    );
}

#[test]
fn a_sample_roundtrips_through_json_bit_for_bit() {
    let original = RawSensorSample::from_values(at(123_456_789), &[0.1, -3.0e-5, 7.123_456_7, 1.0, 2.0, 3.0]);
    let line = serde_json::to_string(&original).expect("запись");
    let restored: RawSensorSample = serde_json::from_str(&line).expect("чтение");
    assert_eq!(restored, original);
    assert_eq!(restored.values(), original.values());
}

#[test]
fn continuous_request_takes_ring_capacity_from_rate_and_window() {
    // 400 Гц × 5 с = 2000, +10 % на дрожание частоты датчика.
    assert_eq!(accelerometer_request().ring_capacity.get(), 2200);
    assert_eq!(accelerometer_request().rate, RawSensorRate::Hertz(rate(400)));
    let on_change =
        RawSensorRequest::on_change(vendor("qti.sensor.light_rear"), NonZeroUsize::new(64).expect("ёмкость"));
    assert_eq!(on_change.ring_capacity.get(), 64);
    assert_eq!(on_change.rate, RawSensorRate::PlatformDefault);
}

#[test]
fn kinds_know_how_many_values_they_carry_and_their_label() {
    assert_eq!(RawSensorKind::Accelerometer.known_value_count(), Some(3));
    assert_eq!(RawSensorKind::GyroscopeUncalibrated.known_value_count(), Some(6));
    assert_eq!(RawSensorKind::AccelerometerUncalibrated.known_value_count(), Some(6));
    assert_eq!(vendor("x").known_value_count(), None);
    assert_eq!(vendor("qti.sensor.rgb_rear").label(), "vendor:qti.sensor.rgb_rear");
    assert_eq!(RawSensorKind::GyroscopeUncalibrated.label(), "gyroscope_uncalibrated");
}

#[test]
fn reporting_mode_is_decoded_from_the_platform_code() {
    assert_eq!(
        SensorReportingMode::from_platform_code(0),
        SensorReportingMode::Continuous
    );
    assert_eq!(
        SensorReportingMode::from_platform_code(1),
        SensorReportingMode::OnChange
    );
    assert_eq!(SensorReportingMode::from_platform_code(2), SensorReportingMode::OneShot);
    assert_eq!(
        SensorReportingMode::from_platform_code(3),
        SensorReportingMode::SpecialTrigger
    );
    assert_eq!(
        SensorReportingMode::from_platform_code(-1),
        SensorReportingMode::Other(-1)
    );
}

#[test]
fn description_roundtrips_through_json_keeping_ndk_gaps_visible() {
    let description = RawSensorDescription {
        kind: vendor("qti.sensor.light_rear"),
        requested_rate: RawSensorRate::PlatformDefault,
        platform: platform_info("qti.sensor.light_rear"),
    };
    let json = serde_json::to_string(&description).expect("запись");
    assert!(json.contains("not_exposed_by_ndk"), "{json}");
    let restored: RawSensorDescription = serde_json::from_str(&json).expect("чтение");
    assert_eq!(restored, description);
}

#[test]
fn nothing_runs_until_somebody_subscribes() {
    let source = FakeSceneSensorSource::new(vec![accelerometer_request()]).with_sensor(
        RawSensorKind::Accelerometer,
        platform_info("android.sensor.accelerometer"),
    );
    assert_eq!(source.scene_sensor_requests(), vec![accelerometer_request()]);
    assert_eq!(source.active_sensors(), 0);
    assert_eq!(source.start_attempts(), 0);
}

#[test]
fn absent_sensor_is_reported_as_absent_and_leaves_nothing_running() {
    let source = FakeSceneSensorSource::new(Vec::new());
    let error = source
        .start_raw_sensor(accelerometer_request())
        .err()
        .expect("датчика нет");
    assert_eq!(
        error,
        RawSensorStartError::SensorAbsent {
            sensor: "accelerometer".to_owned()
        }
    );
    assert_eq!(source.active_sensors(), 0);
}

#[test]
fn platform_failure_is_distinct_from_absent_and_leaves_nothing_running() {
    let source = FakeSceneSensorSource::new(Vec::new())
        .with_failing_sensor(RawSensorKind::GyroscopeUncalibrated, "регистрация отклонена");
    let request = RawSensorRequest::continuous(RawSensorKind::GyroscopeUncalibrated, rate(400), Duration::from_secs(1));
    let error = source.start_raw_sensor(request).err().expect("сбой");
    assert!(
        matches!(&error, RawSensorStartError::PlatformFailure { reason, .. } if reason == "регистрация отклонена"),
        "{error:?}"
    );
    assert_eq!(source.active_sensors(), 0);
}

#[test]
fn second_subscription_to_the_same_sensor_is_refused_and_does_not_disturb_the_first() {
    let source = FakeSceneSensorSource::new(Vec::new()).with_sensor(
        RawSensorKind::Accelerometer,
        platform_info("android.sensor.accelerometer"),
    );
    let first = source
        .start_raw_sensor(accelerometer_request())
        .expect("первая подписка");
    let mut reader = first.reader_from_oldest();
    source.emit(
        &RawSensorKind::Accelerometer,
        RawSensorSample::from_values(at(1), &[0.0, 0.0, 9.8]),
    );
    let error = source.start_raw_sensor(accelerometer_request()).err().expect("занято");
    assert_eq!(
        error,
        RawSensorStartError::AlreadyRunning {
            sensor: "accelerometer".to_owned()
        }
    );
    // Первая подписка жива и получает отсчёты, счётчики не тронуты отказом второй.
    assert_eq!(source.active_sensors(), 1);
    assert_eq!(reader.read_available().samples.len(), 1);
    assert_eq!(first.stats().stored, 1);
}

#[test]
fn subscription_delivers_each_sample_once_with_description_and_stops_on_drop() {
    let source = FakeSceneSensorSource::new(Vec::new())
        .with_sensor(vendor("qti.sensor.light_rear"), platform_info("qti.sensor.light_rear"));
    let request = RawSensorRequest::on_change(vendor("qti.sensor.light_rear"), NonZeroUsize::new(4).expect("ёмкость"));
    let subscription = source.start_raw_sensor(request).expect("подписка");
    assert_eq!(subscription.description().platform.string_type, "qti.sensor.light_rear");
    assert_eq!(
        subscription.description().requested_rate,
        RawSensorRate::PlatformDefault
    );
    assert_eq!(subscription.description().kind, vendor("qti.sensor.light_rear"));
    let mut reader = subscription.reader_from_oldest();
    for time in 1..=3 {
        source.emit(
            &vendor("qti.sensor.light_rear"),
            RawSensorSample::from_values(at(time), &[time as f32; 16]),
        );
    }
    let batch = reader.read_available();
    assert_eq!(batch.samples.len(), 3);
    assert_eq!(batch.samples[2].values().len(), 16);
    assert!(reader.read_available().is_empty());
    // Явная остановка освобождает датчик так же, как Drop; повторно запустить его можно.
    subscription.stop();
    assert_eq!(source.active_sensors(), 0);
    assert_eq!(
        source.emit(
            &vendor("qti.sensor.light_rear"),
            RawSensorSample::from_values(at(9), &[0.0])
        ),
        None
    );
    let again = source
        .start_raw_sensor(RawSensorRequest::on_change(
            vendor("qti.sensor.light_rear"),
            NonZeroUsize::new(4).expect("ёмкость"),
        ))
        .expect("после остановки датчик свободен");
    assert_eq!(source.active_sensors(), 1);
    drop(again);
    assert_eq!(source.active_sensors(), 0);
}

#[test]
fn small_ring_reports_loss_to_a_slow_reader_of_a_subscription() {
    let source = FakeSceneSensorSource::new(Vec::new()).with_sensor(
        RawSensorKind::Accelerometer,
        platform_info("android.sensor.accelerometer"),
    );
    let request = RawSensorRequest::on_change(RawSensorKind::Accelerometer, NonZeroUsize::new(2).expect("ёмкость"));
    let subscription = source.start_raw_sensor(request).expect("подписка");
    let mut reader = subscription.reader_from_oldest();
    for time in 1..=5 {
        source.emit(
            &RawSensorKind::Accelerometer,
            RawSensorSample::from_values(at(time), &[0.0, 0.0, 9.8]),
        );
    }
    let batch = reader.read_available();
    assert_eq!(batch.loss.map(|loss| loss.lost_samples), Some(3));
    assert_eq!(batch.samples.len(), 2);
}

#[test]
fn non_finite_sample_through_a_subscription_is_counted_in_its_stats() {
    let source = FakeSceneSensorSource::new(Vec::new()).with_sensor(
        RawSensorKind::GyroscopeUncalibrated,
        platform_info("android.sensor.gyroscope_uncalibrated"),
    );
    let request = RawSensorRequest::continuous(RawSensorKind::GyroscopeUncalibrated, rate(400), Duration::from_secs(1));
    let subscription = source.start_raw_sensor(request).expect("подписка");
    let outcome = source.emit(
        &RawSensorKind::GyroscopeUncalibrated,
        RawSensorSample::from_values(at(1), &[f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0]),
    );
    assert_eq!(outcome, Some(RingPushOutcome::RejectedNonFinite));
    assert_eq!(subscription.stats().rejected_non_finite, 1);
    assert!(subscription.reader_from_oldest().read_available().is_empty());
}

#[test]
fn a_sample_from_foreign_json_with_an_oversized_value_count_is_clamped_not_a_panic() {
    let mut json: serde_json::Value =
        serde_json::to_value(RawSensorSample::from_values(at(1), &[1.0, 2.0])).expect("запись");
    json["value_count"] = serde_json::json!(99);
    let restored: RawSensorSample = serde_json::from_value(json).expect("чтение");
    assert_eq!(restored.values().len(), RAW_SENSOR_MAX_VALUES);
}

#[test]
fn a_reader_can_start_a_margin_before_a_moment_and_skips_older_samples() {
    let source = FakeSceneSensorSource::new(Vec::new()).with_sensor(
        RawSensorKind::Accelerometer,
        platform_info("android.sensor.accelerometer"),
    );
    let subscription = source.start_raw_sensor(accelerometer_request()).expect("подписка");
    for time in [10, 20, 30, 40] {
        source.emit(
            &RawSensorKind::Accelerometer,
            RawSensorSample::from_values(at(time), &[0.0, 0.0, 9.8]),
        );
    }
    let batch = subscription.reader_from_time(at(25)).read_available();
    assert_eq!(
        batch
            .samples
            .iter()
            .map(|sample| sample.time.as_nanos())
            .collect::<Vec<_>>(),
        vec![30, 40]
    );
    assert_eq!(batch.loss, None);
}
