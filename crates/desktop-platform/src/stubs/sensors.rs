//! Датчики на ПК: движение и датчики сцены. Подписки живые, но данных нет, как у ПК-стенда.
//!
//! * гироскоп — пустое кольцо (телефон «лежит неподвижно», стабилизации нечего считать);
//! * ориентация — подписка с нулём показаний акселерометра (честно: датчика нет); поворот
//!   телефона на ПК приходит событиями из клавиш (`input::keys`), а не с датчика;
//! * гравитация — пустой ящик;
//! * датчики сцены — список запросов пуст, а любой запрос получает «такого датчика нет».

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use shell_contract::gravity::{GravitySlot, GravitySubscription};
use shell_contract::motion::{
    GyroRequest, GyroSubscription, MotionRing, MotionSource, OrientationSubscription, SensorSourceError,
};
use shell_contract::raw_sensor::{RawSensorRequest, RawSensorStartError, RawSensorSubscription, SceneSensorSource};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Заглушка `MotionSource`.
pub struct DesktopMotion {
    journal: RunJournal,
}

impl DesktopMotion {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl MotionSource for DesktopMotion {
    fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        self.journal.record(
            StubService::Motion,
            "start_gyro",
            "кольцо без данных",
            StubOutcome::Unsupported,
        );
        Ok(GyroSubscription::new(
            Arc::new(MotionRing::new(request.ring_capacity())),
            Box::new(()),
        ))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        self.journal.record(
            StubService::Motion,
            "start_orientation",
            "поворот — клавишами Ctrl+стрелки",
            StubOutcome::Unsupported,
        );
        Ok(OrientationSubscription::new(Arc::new(AtomicU64::new(0)), Box::new(())))
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        self.journal.record(
            StubService::Motion,
            "start_gravity",
            "ящик без данных",
            StubOutcome::Unsupported,
        );
        Ok(GravitySubscription::new(Arc::new(GravitySlot::new()), Box::new(())))
    }
}

/// Заглушка `SceneSensorSource`: датчиков сцены на ПК нет.
pub struct DesktopSceneSensors {
    journal: RunJournal,
}

impl DesktopSceneSensors {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl SceneSensorSource for DesktopSceneSensors {
    fn scene_sensor_requests(&self) -> Vec<RawSensorRequest> {
        self.journal.record(
            StubService::SceneSensors,
            "scene_sensor_requests",
            "список пуст",
            StubOutcome::Unsupported,
        );
        Vec::new()
    }

    fn start_raw_sensor(&self, request: RawSensorRequest) -> Result<RawSensorSubscription, RawSensorStartError> {
        let sensor = request.kind.label();
        self.journal.record(
            StubService::SceneSensors,
            "start_raw_sensor",
            &sensor,
            StubOutcome::Unsupported,
        );
        Err(RawSensorStartError::SensorAbsent { sensor })
    }
}
