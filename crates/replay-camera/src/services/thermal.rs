//! Нагрев из сцены: стартовый статус из манифеста и смены из журнала (схема 3).

use std::sync::Arc;

use camera_source::SourceEvent;
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};

use super::Context;
use super::library::ThermalTrack;
use super::worker::{SensorPump, Worker};

/// Нагрев «сейчас»: дорожка и число уже случившихся смен. До начала показа — начало первой сцены.
fn reading(context: &Context, now: i64) -> Option<(&ThermalTrack, ThermalStatus, usize)> {
    if let Some((leg, scene)) = context.current() {
        let track = scene.thermal.as_ref()?;
        let until = leg.pc_end_ns.map_or(now, |end| end.min(now));
        let (status, passed) = track.status_at(leg.to_scene(until));
        return Some((track, status, passed));
    }
    let track = context.scenes.iter().find_map(|scene| scene.thermal.as_ref())?;
    Some((track, track.start, 0))
}

pub(super) struct SceneThermal {
    context: Arc<Context>,
}

impl SceneThermal {
    pub(super) fn new(context: Arc<Context>) -> Self {
        Self { context }
    }
}

impl ThermalSource for SceneThermal {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        reading(&self.context, self.context.time.boottime_ns())
            .map(|(_, status, _)| status)
            .ok_or_else(|| ThermalSourceError::Unavailable("в сцене нагрев не записан".to_owned()))
    }

    /// Запас записан только в начале сцены и не зависит от горизонта; после смены статуса он неизвестен.
    fn headroom(&self, _forecast: HeadroomForecast) -> ThermalHeadroom {
        match reading(&self.context, self.context.time.boottime_ns()) {
            Some((track, _, 0)) => track
                .start_headroom
                .map_or(ThermalHeadroom::Unavailable, ThermalHeadroom::from_platform_value),
            _ => ThermalHeadroom::Unavailable,
        }
    }
}

/// Поток событий: отдаёт статус сразу и дальше при каждой смене (на новом витке — снова стартовый).
pub(super) fn spawn_events(context: Arc<Context>) -> std::io::Result<(Arc<SensorPump>, Worker)> {
    let mut delivered = None;
    let tick = context.config.thermal_tick;
    let worker_context = Arc::clone(&context);
    let pump = SensorPump::new(move || {
        let Some((_, status, _)) = reading(&context, context.sensor_now()) else {
            return;
        };
        if delivered == Some(status) {
            return;
        }
        if let Some(listener) = context.listener() {
            listener.deliver(SourceEvent::Thermal(status));
            delivered = Some(status);
        }
    });
    let ticked = Arc::clone(&pump);
    let worker = Worker::spawn("sim-thermal", tick, move || {
        // Под водителем смены нагрева уходят только по его заказу.
        if !worker_context.is_driven() {
            ticked.run();
        }
    })?;
    Ok((pump, worker))
}
