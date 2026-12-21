//! Ориентация телефона по акселерометру сцены.
//!
//! Прореживатель и классификатор — те же, что на телефоне (`android_shell::orientation_input`), с порогами по
//! умолчанию; событие уходит источнику только при смене, пока жива подписка.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use android_shell::orientation_classifier::AccelerationSample;
use android_shell::orientation_input::OrientationInput;
use camera_source::SourceEvent;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{OrientationSubscription, SensorSourceError};

use super::Context;
use super::cursor::TrackCursor;
use super::worker::{Worker, boottime_now_ns};

pub(super) const ACCELEROMETER_SENSOR: &str = "accelerometer";

pub(super) fn subscribe(context: Arc<Context>) -> Result<OrientationSubscription, SensorSourceError> {
    let failure = |reason: String| SensorSourceError::PlatformFailure {
        sensor: ACCELEROMETER_SENSOR,
        reason,
    };
    let mut input = OrientationInput::new(
        context.shell.orientation,
        context.shell.accelerometer_rate,
        context.shell.orientation_min_interval,
    )
    .map_err(|error| failure(error.to_string()))?;
    let prehistory_ns = i64::try_from(context.config.prehistory.as_nanos()).unwrap_or(i64::MAX);
    let mut cursor = TrackCursor::new(boottime_now_ns(), prehistory_ns);
    let samples_seen = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&samples_seen);
    let tick = context.config.sensor_tick;
    let step = move || {
        // Пока событие некому отдать, отсчёты не тратим: иначе первая ориентация пропала бы.
        let Some(listener) = context.listener() else { return };
        let Some((leg, scene)) = context.current() else { return };
        for index in cursor.take_due(&leg, &scene.accelerometer, boottime_now_ns()) {
            let sample = scene.accelerometer[index];
            let [x, y, z] = sample.value;
            counter.fetch_add(1, Ordering::Relaxed);
            let changed = input.observe(AccelerationSample {
                x,
                y,
                z,
                time: BoottimeNanos::from_nanos(leg.to_pc(sample.scene_ns)),
            });
            if let Some(orientation) = changed {
                listener.deliver(SourceEvent::Orientation(orientation));
            }
        }
    };
    let worker = Worker::spawn("sim-orientation", tick, step).map_err(|error| failure(error.to_string()))?;
    Ok(OrientationSubscription::new(samples_seen, Box::new(worker)))
}
