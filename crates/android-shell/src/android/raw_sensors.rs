//! Датчики сцены на телефоне: акселерометр 400 Гц, необработанные гироскоп и акселерометр,
//! датчики производителя (реализация `SceneSensorSource`).
//!
//! Имена потоков короче 16 символов: Linux обрезает длиннее (`fasticamera-raw-…` у всех слилось бы в одно имя).
//!
//! Каждая подписка — свой поток датчика со своей регистрацией и своей занятостью
//! ([`crate::raw_sensor_claims::RawSensorClaims`]): ориентация и запасная гравитация читают акселерометр
//! как раньше, на 50 Гц, отдельными регистрациями. Пока никто не подписан — нет ни потоков, ни регистраций.
//!
//! Отсчёты кладутся в кольцо подписки как есть (все значения события, без пересчёта); не-число и
//! нарушение порядка времени кольцо отбрасывает и считает, в лог попадает на степенях двойки.
//! Этот модуль без `unsafe`: вызовы NDK — в `sensor_thread`.

use std::ffi::CString;
use std::sync::Arc;

use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::SensorSourceError;
use shell_contract::raw_sensor::{
    RAW_SENSOR_MAX_VALUES, RawSensorDescription, RawSensorKind, RawSensorRate, RawSensorRequest, RawSensorSample,
    RawSensorStartError, RawSensorSubscription, SceneSensorSource,
};
use shell_contract::sensor_ring::{RingPushOutcome, SampleRing};

use super::runtime::ShellRuntime;
use super::sensor_thread::{
    SensorDelivery, SensorSelector, SensorThread, SensorThreadSpec, event_values, start_sensor_thread,
};
use super::services::AndroidShellServices;

/// Пишет в лог об отброшенном отсчёте, но только когда счётчик отброшенных — степень двойки
/// (400 отсчётов в секунду иначе залили бы лог). Вид сообщения — как у гравитации.
pub(super) fn warn_rejected_sample(sensor: &str, rejected: u64) {
    if rejected.is_power_of_two() {
        tracing::warn!(
            target: "fasticamera::shell",
            sensor,
            rejected,
            "показание датчика отброшено"
        );
    }
}

/// Держит поток датчика сцены и снимает занятость при уничтожении подписки.
struct RawSensorLease {
    // Порядок важен: сначала останавливаем поток, потом освобождаем занятость.
    thread: Option<SensorThread>,
    runtime: Arc<ShellRuntime>,
    kind: RawSensorKind,
}

impl Drop for RawSensorLease {
    fn drop(&mut self) {
        drop(self.thread.take());
        self.runtime.raw_sensor_claims().release(&self.kind);
    }
}

/// Куда идёт отсчёт одного вида датчика и как включить датчик.
struct RawSensorPlan {
    sensor_name: &'static str,
    selector: SensorSelector,
    delivery: SensorDelivery,
    thread_name: String,
    /// Сколько значений события сохранять (у датчика производителя — все 16).
    value_count: usize,
}

fn plan_raw_sensor(request: &RawSensorRequest) -> Result<RawSensorPlan, RawSensorStartError> {
    let delivery = match request.rate {
        RawSensorRate::Hertz(rate) => SensorDelivery::Periodic(rate.sampling_period()),
        RawSensorRate::PlatformDefault => SensorDelivery::PlatformDefaultRate,
    };
    let value_count = request.kind.known_value_count().unwrap_or(RAW_SENSOR_MAX_VALUES);
    let (sensor_name, selector, thread_name) = match &request.kind {
        RawSensorKind::Accelerometer => (
            "accelerometer_raw",
            SensorSelector::DefaultOfType(ndk_sys::ASENSOR_TYPE_ACCELEROMETER),
            "fc-raw-acc".to_owned(),
        ),
        RawSensorKind::GyroscopeUncalibrated => (
            "gyroscope_uncalibrated",
            SensorSelector::DefaultOfType(ndk_sys::ASENSOR_TYPE_GYROSCOPE_UNCALIBRATED),
            "fc-raw-gyro-u".to_owned(),
        ),
        RawSensorKind::AccelerometerUncalibrated => (
            "accelerometer_uncalibrated",
            SensorSelector::DefaultOfType(ndk_sys::ASENSOR_TYPE_ACCELEROMETER_UNCALIBRATED),
            "fc-raw-acc-u".to_owned(),
        ),
        RawSensorKind::Vendor { string_type } => {
            let c_string = CString::new(string_type.as_str()).map_err(|_| RawSensorStartError::PlatformFailure {
                sensor: request.kind.label(),
                reason: "строковый тип датчика содержит нулевой символ".to_owned(),
            })?;
            (
                "vendor_sensor",
                SensorSelector::VendorStringType(c_string),
                "fc-raw-vendor".to_owned(),
            )
        }
    };
    Ok(RawSensorPlan {
        sensor_name,
        selector,
        delivery,
        thread_name,
        value_count,
    })
}

/// Переводит ошибку потока датчика в ошибку сцены, названную по виду датчика.
fn start_error(kind: &RawSensorKind, error: SensorSourceError) -> RawSensorStartError {
    let sensor = kind.label();
    match error {
        SensorSourceError::SensorAbsent { .. } => RawSensorStartError::SensorAbsent { sensor },
        SensorSourceError::AlreadyRunning { .. } => RawSensorStartError::AlreadyRunning { sensor },
        SensorSourceError::PlatformFailure { reason, .. } => RawSensorStartError::PlatformFailure { sensor, reason },
    }
}

impl SceneSensorSource for AndroidShellServices {
    fn scene_sensor_requests(&self) -> Vec<RawSensorRequest> {
        self.runtime().config().scene_sensors.requests()
    }

    fn start_raw_sensor(&self, request: RawSensorRequest) -> Result<RawSensorSubscription, RawSensorStartError> {
        let plan = plan_raw_sensor(&request)?;
        let runtime = self.runtime();
        if !runtime.raw_sensor_claims().try_claim(&request.kind) {
            return Err(RawSensorStartError::AlreadyRunning {
                sensor: request.kind.label(),
            });
        }
        // Занятость уже взята: аренда снимет её и при ошибке запуска (thread = None).
        let mut lease = RawSensorLease {
            thread: None,
            runtime: Arc::clone(runtime),
            kind: request.kind.clone(),
        };
        let ring = Arc::new(SampleRing::new(request.ring_capacity));
        let writer = Arc::clone(&ring);
        let value_count = plan.value_count;
        // В лог — метка вида датчика (у датчиков производителя в ней строковый тип), а не общее имя потока.
        let log_label = request.kind.label();
        let spec = SensorThreadSpec {
            sensor_name: plan.sensor_name,
            selector: plan.selector,
            delivery: plan.delivery,
            package_name: self.package_name(),
            thread_name: plan.thread_name,
        };
        let thread = start_sensor_thread(spec, move |event| {
            let values = event_values(event);
            let sample =
                RawSensorSample::from_values(BoottimeNanos::from_nanos(event.timestamp), &values[..value_count]);
            match writer.push(sample) {
                RingPushOutcome::RejectedNonFinite => {
                    warn_rejected_sample(&log_label, writer.stats().rejected_non_finite);
                }
                RingPushOutcome::RejectedOutOfOrder => {
                    warn_rejected_sample(&log_label, writer.stats().rejected_out_of_order);
                }
                RingPushOutcome::Stored | RingPushOutcome::StoredEvictingOldest => {}
            }
        })
        .map_err(|error| start_error(&request.kind, error))?;
        let description = RawSensorDescription {
            kind: request.kind.clone(),
            requested_rate: request.rate,
            platform: thread.platform_info().clone(),
        };
        tracing::info!(
            target: "fasticamera::shell",
            sensor = %request.kind.label(),
            platform_name = %description.platform.name,
            handle = ?description.platform.handle,
            wake_up = description.platform.is_wake_up,
            "датчик сцены запущен"
        );
        lease.thread = Some(thread);
        Ok(RawSensorSubscription::new(ring, description, Box::new(lease)))
    }
}
