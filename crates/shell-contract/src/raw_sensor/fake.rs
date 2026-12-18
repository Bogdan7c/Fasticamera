//! Подставной источник датчиков сцены для тестов потребителей (рекордер сцены, приложение).
//!
//! Ведёт себя как оболочка телефона: датчик занят одной подпиской (вторая — `AlreadyRunning`),
//! отсутствующий датчик — `SensorAbsent`, сбой регистрации — `PlatformFailure`; пока подписки нет —
//! нет и «потока» (счётчик [`FakeSceneSensorSource::active_sensors`] равен нулю), а снятие подписки
//! освобождает датчик. Отсчёты в кольцо подписки кладёт сам тест ([`FakeSceneSensorSource::emit`]) —
//! он играет роль потока датчика.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::{
    RawSensorDescription, RawSensorKind, RawSensorRequest, RawSensorSample, RawSensorStartError, RawSensorSubscription,
    SceneSensorSource, SensorPlatformInfo,
};
use crate::sensor_ring::{RingPushOutcome, SampleRing};

/// Как подставной датчик отвечает на запуск.
#[derive(Debug, Clone)]
enum FakeSensorBehavior {
    Present(SensorPlatformInfo),
    PlatformFailure { reason: String },
}

struct FakeState {
    behaviors: BTreeMap<RawSensorKind, FakeSensorBehavior>,
    /// Кольца работающих подписок: пока вид здесь — он «занят».
    active: BTreeMap<RawSensorKind, Arc<SampleRing<RawSensorSample>>>,
    start_attempts: u64,
}

/// Подставной [`SceneSensorSource`]. Датчик, о котором источник не знает, — «на телефоне нет».
pub struct FakeSceneSensorSource {
    requests: Vec<RawSensorRequest>,
    state: Arc<Mutex<FakeState>>,
}

/// Снимает занятость датчика при уничтожении подписки (как поток датчика телефона).
struct ReleaseOnDrop {
    state: Arc<Mutex<FakeState>>,
    kind: RawSensorKind,
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        lock(&self.state).active.remove(&self.kind);
    }
}

fn lock(state: &Mutex<FakeState>) -> std::sync::MutexGuard<'_, FakeState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeSceneSensorSource {
    /// Источник, который по [`SceneSensorSource::scene_sensor_requests`] отдаёт `requests`.
    pub fn new(requests: Vec<RawSensorRequest>) -> Self {
        Self {
            requests,
            state: Arc::new(Mutex::new(FakeState {
                behaviors: BTreeMap::new(),
                active: BTreeMap::new(),
                start_attempts: 0,
            })),
        }
    }

    /// Датчик есть и описывается как `platform`.
    #[must_use]
    pub fn with_sensor(self, kind: RawSensorKind, platform: SensorPlatformInfo) -> Self {
        lock(&self.state)
            .behaviors
            .insert(kind, FakeSensorBehavior::Present(platform));
        self
    }

    /// Датчик есть, но платформа отказывает в регистрации.
    #[must_use]
    pub fn with_failing_sensor(self, kind: RawSensorKind, reason: &str) -> Self {
        lock(&self.state).behaviors.insert(
            kind,
            FakeSensorBehavior::PlatformFailure {
                reason: reason.to_owned(),
            },
        );
        self
    }

    /// Сколько датчиков включено прямо сейчас (у телефона — сколько потоков датчиков живо).
    pub fn active_sensors(&self) -> usize {
        lock(&self.state).active.len()
    }

    /// Сколько раз вызывали `start_raw_sensor` (включая неудачные).
    pub fn start_attempts(&self) -> u64 {
        lock(&self.state).start_attempts
    }

    /// Роль потока датчика: кладёт отсчёт в кольцо работающей подписки на `kind`.
    /// `None` — подписки на этот датчик сейчас нет.
    pub fn emit(&self, kind: &RawSensorKind, sample: RawSensorSample) -> Option<RingPushOutcome> {
        // Кольцо берём под замком, а пишем уже без него: поток датчика телефона замок источника не держит.
        let ring = lock(&self.state).active.get(kind).cloned()?;
        Some(ring.push(sample))
    }
}

impl SceneSensorSource for FakeSceneSensorSource {
    fn scene_sensor_requests(&self) -> Vec<RawSensorRequest> {
        self.requests.clone()
    }

    fn start_raw_sensor(&self, request: RawSensorRequest) -> Result<RawSensorSubscription, RawSensorStartError> {
        let label = request.kind.label();
        let mut state = lock(&self.state);
        state.start_attempts += 1;
        let behavior = state.behaviors.get(&request.kind).cloned();
        let platform = match behavior {
            None => return Err(RawSensorStartError::SensorAbsent { sensor: label }),
            Some(FakeSensorBehavior::PlatformFailure { reason }) => {
                return Err(RawSensorStartError::PlatformFailure { sensor: label, reason });
            }
            Some(FakeSensorBehavior::Present(platform)) => platform,
        };
        if state.active.contains_key(&request.kind) {
            return Err(RawSensorStartError::AlreadyRunning { sensor: label });
        }
        let ring = Arc::new(SampleRing::new(request.ring_capacity));
        state.active.insert(request.kind.clone(), Arc::clone(&ring));
        let release = ReleaseOnDrop {
            state: Arc::clone(&self.state),
            kind: request.kind.clone(),
        };
        let description = RawSensorDescription {
            kind: request.kind,
            requested_rate: request.rate,
            platform,
        };
        Ok(RawSensorSubscription::new(ring, description, Box::new(release)))
    }
}
