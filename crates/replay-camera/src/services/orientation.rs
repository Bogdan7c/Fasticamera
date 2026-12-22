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
use super::cursor::{TrackCursor, typical_period_ns, value_at};
use super::worker::{SensorPump, Worker};
use crate::timeline::LegKind;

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
    let mut cursor = TrackCursor::new(context.time.boottime_ns(), prehistory_ns);
    let samples_seen = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&samples_seen);
    let tick = context.config.sensor_tick;
    let timeline = context.timeline.clone();
    let worker_context = Arc::clone(&context);
    let pump = SensorPump::new(move || {
        // Пока событие некому отдать, отсчёты не тратим: иначе первая ориентация пропала бы.
        let Some(listener) = context.listener() else { return };
        let Some((leg, scene)) = context.current() else { return };
        let track = &scene.accelerometer;
        let mut observe = |time_ns: i64, [x, y, z]: [f32; 3]| {
            counter.fetch_add(1, Ordering::Relaxed);
            let changed = input.observe(AccelerationSample {
                x,
                y,
                z,
                time: BoottimeNanos::from_nanos(time_ns),
            });
            if let Some(orientation) = changed {
                listener.deliver(SourceEvent::Orientation(orientation));
            }
        };
        let now = context.sensor_now();
        if matches!(leg.kind, LegKind::Still { .. }) {
            // Неподвижный телефон: акселерометр показывает то же, что в стоящий момент сцены.
            let (Some(held), Some(period_ns)) = (value_at(track, leg.scene_start_ns), typical_period_ns(track)) else {
                return;
            };
            for stamp_ns in cursor.take_still(&leg, period_ns, now) {
                observe(stamp_ns, held);
            }
            return;
        }
        for index in cursor.take_due(&leg, track, now) {
            let sample = track[index];
            observe(leg.to_pc(sample.scene_ns), sample.value);
        }
    });
    timeline.attach_pump(&pump);
    let tick_pump = move || {
        // Под водителем отсчёты уходят только по его заказу.
        if !worker_context.is_driven() {
            pump.run();
        }
    };
    let worker = Worker::spawn("sim-orientation", tick, tick_pump).map_err(|error| failure(error.to_string()))?;
    Ok(OrientationSubscription::new(samples_seen, Box::new(worker)))
}
