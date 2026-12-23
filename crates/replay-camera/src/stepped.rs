//! Проигрыватель сцены под пошаговым водителем: [`SteppedFeed`] над часами сцены, позициями и службами датчиков.
//!
//! Все вызовы делает водитель, пока потоки приложения стоят (контракт `camera_source::stepping`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use camera_source::{
    MaterialSegment, NothingDue, OrderOutcome, PhoneTempoError, PhoneTempoRelease, SteppedFeed, TakeControlError,
    UpcomingFrame,
};
use scene_inputs::SceneStream;
use shell_contract::answer_schedule::{PhoneTempoPorts, PhoneTempoReport, SharedAnswerSchedule};
use shell_contract::clock::BoottimeNanos;
use shell_contract::white_schedule::SharedWhiteExchangeSchedule;

use crate::device::VirtualDevice;
use crate::phone_tempo::{PhoneSchedule, ScheduleSetup};
use crate::playback::playlist::Playlist;
use crate::playback::stage::Notices;
use crate::playback::stepping::SegmentPlan;
use crate::playback::transport::SceneTransport;
use crate::scene_time::SceneTime;
use crate::services::ReplayServices;
use crate::timeline::PlaybackTimeline;

/// Подача сцены по шагам.
pub(crate) struct SceneSteppedFeed {
    pub(crate) device: Arc<VirtualDevice>,
    pub(crate) time: Arc<SceneTime>,
    pub(crate) transport: Arc<SceneTransport>,
    pub(crate) services: Arc<ReplayServices>,
    /// Шкала и пометки: по ним расписание темпа телефона переводит метки и называет отступления.
    pub(crate) timeline: PlaybackTimeline,
    pub(crate) notices: Notices,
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

    fn follow_phone_tempo(&self) -> Result<PhoneTempoPorts, PhoneTempoError> {
        if self.backend_taken.load(Ordering::SeqCst) {
            return Err(PhoneTempoError::AlreadyRunning);
        }
        let stepping = self.transport.stepping();
        let plan = stepping.plan().ok_or(PhoneTempoError::ControlNotTaken)?;
        let material = self.device.primary();
        let recorded = material.phone_tempo().cloned().ok_or(PhoneTempoError::NotRecorded)?;
        let frames_ns = Playlist::of_stream(material, plan.stream())
            .shots
            .iter()
            .map(|shot| shot.scene_ns)
            .collect();
        let has_second_camera = plan.stream() == SceneStream::Main
            && material
                .runs(SceneStream::Secondary)
                .iter()
                .any(|run| run.frames().next().is_some());
        let unsupported = if has_second_camera {
            vec!["темп телефона не повторяется для второй камеры: её потери и ответы телефон не записывает".to_owned()]
        } else {
            Vec::new()
        };
        let schedule = Arc::new(PhoneSchedule::new(ScheduleSetup {
            recorded,
            frames_ns,
            first_ns: plan.first_ns(),
            last_ns: plan.last_ns(),
            timeline: self.timeline.clone(),
            notices: self.notices.clone(),
            unsupported,
        }));
        stepping.follow_phone(Arc::clone(&schedule));
        Ok(PhoneTempoPorts {
            answers: Arc::clone(&schedule) as SharedAnswerSchedule,
            white: schedule as SharedWhiteExchangeSchedule,
        })
    }

    fn release_phone_tempo(&self) -> PhoneTempoRelease {
        match self.transport.stepping().phone() {
            Some(schedule) => {
                schedule.release();
                PhoneTempoRelease::Released
            }
            None => PhoneTempoRelease::NotFollowed,
        }
    }

    fn phone_tempo_report(&self) -> Option<PhoneTempoReport> {
        self.transport.stepping().phone().map(|schedule| schedule.report())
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

    fn scene_time_of(&self, sensor_ns: i64) -> Option<i64> {
        self.services.played_scene_time(sensor_ns)
    }
}
