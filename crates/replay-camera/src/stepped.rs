//! Проигрыватель сцены под пошаговым водителем: [`SteppedFeed`] над часами сцены, позициями и службами датчиков.
//!
//! Все вызовы делает водитель, пока потоки приложения стоят (контракт `camera_source::stepping`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use camera_source::{MaterialSegment, NothingDue, OrderOutcome, SteppedFeed, TakeControlError, UpcomingFrame};
use scene_inputs::SceneStream;
use shell_contract::clock::BoottimeNanos;

use crate::device::VirtualDevice;
use crate::playback::stepping::SegmentPlan;
use crate::playback::transport::SceneTransport;
use crate::scene_time::SceneTime;
use crate::services::ReplayServices;

/// Подача сцены по шагам.
pub(crate) struct SceneSteppedFeed {
    pub(crate) device: Arc<VirtualDevice>,
    pub(crate) time: Arc<SceneTime>,
    pub(crate) transport: Arc<SceneTransport>,
    pub(crate) services: Arc<ReplayServices>,
    /// Отдан ли уже бэкенд камеры: после этого управление не берут.
    pub(crate) backend_taken: Arc<AtomicBool>,
    pub(crate) clock_lead_in: Duration,
}

impl SteppedFeed for SceneSteppedFeed {
    fn take_control(&self, segment: MaterialSegment) -> Result<(), TakeControlError> {
        if self.backend_taken.load(Ordering::SeqCst) {
            return Err(TakeControlError::AlreadyRunning);
        }
        let material = self.device.primary();
        // Отрезок задаётся по тому потоку, который играет основная камера.
        let stream = if material
            .runs(SceneStream::Main)
            .iter()
            .any(|run| run.frames().next().is_some())
        {
            SceneStream::Main
        } else {
            SceneStream::Secondary
        };
        let plan = SegmentPlan::resolve(segment, material, stream)?;
        self.time.hand_to_driver(plan.first_ns(), self.clock_lead_in);
        self.services.take_control();
        self.transport.take_control(plan);
        Ok(())
    }

    fn upcoming(&self) -> UpcomingFrame {
        self.transport.stepping().upcoming()
    }

    fn advance_clock(&self, to: BoottimeNanos) {
        self.time.drive_to(to.as_nanos());
    }

    fn deliver_sensors(&self) {
        let target = self.transport.stepping().sensor_target();
        self.services.deliver_sensors(&target);
    }

    fn order_frame(&self) -> Result<(), NothingDue> {
        self.transport.stepping().order()
    }

    fn last_order(&self) -> OrderOutcome {
        self.transport.stepping().last_order()
    }

    fn hold_before_material(&self) {
        self.transport.hold_before_material();
    }

    fn begin_material(&self) {
        self.transport.begin_material();
    }
}
