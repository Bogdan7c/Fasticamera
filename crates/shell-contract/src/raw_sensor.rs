//! Датчики сцены: сырые отсчёты «как есть» и описание датчика из платформы (FR76, FR89, E80, E87).
//!
//! Сцена RAW пишет железо, а не решения алгоритмов. Помимо гироскопа и гравитации (`crate::motion`,
//! `crate::gravity`) ей нужны датчики, которые приложению раньше не требовались:
//! * акселерометр на 400 Гц (ориентация читает его на 50 Гц и отсчёты наружу не отдаёт);
//! * необработанные гироскоп и акселерометр — шесть значений: сырые x, y, z и оценка смещения нуля,
//!   которую считает сам телефон (будущий стабилизатор сможет оценивать смещение сам);
//! * датчики света у задней камеры (цвет, спектр, мерцание) — датчики производителя, ищутся по
//!   строковому типу; значения пишутся как есть, в формате производителя.
//!
//! Раскладка:
//! * этот файл — запрос ([`RawSensorRequest`]), отсчёт ([`RawSensorSample`]), подписка
//!   ([`RawSensorSubscription`]), ошибки запуска и трейт источника [`SceneSensorSource`];
//! * [`description`] — описание датчика из платформы (имя, производитель, типы, разрешение, режим отчёта…);
//! * `fake` (фича `fake-scene-sensors` или тесты) — подставной источник для тестов потребителей.
//!
//! Принципы:
//! * пока никто не подписан — ноль: ни потоков, ни регистраций датчиков (батарея);
//! * подписка отдаёт кольцо с курсорами ([`crate::sensor_ring`]): читатель получает каждый отсчёт ровно
//!   один раз и явный отчёт, если кольцо его обогнало;
//! * отсчёт с не-числом не теряется молча: кольцо отбрасывает его и считает в
//!   [`RawSensorSubscription::stats`] (`rejected_non_finite`).

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::clock::BoottimeNanos;
use crate::motion::SensorRate;
use crate::sensor_ring::{RingReader, RingSample, RingStats, SampleRing};

pub mod description;
#[cfg(any(test, feature = "fake-scene-sensors"))]
pub mod fake;
#[cfg(test)]
mod tests;

pub use description::{PlatformValue, RawSensorDescription, RawSensorRate, SensorPlatformInfo, SensorReportingMode};

/// Сколько значений в одном событии датчика (длина `float data[16]` у `ASensorEvent`; в NDK число
/// осмысленных значений не сообщается).
pub const RAW_SENSOR_MAX_VALUES: usize = 16;

/// Какой датчик нужен сцене.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawSensorKind {
    /// Акселерометр (калиброванный платформой) на своей регистрации, отдельной от ориентации.
    Accelerometer,
    /// Необработанный гироскоп: 6 значений — сырые x, y, z и оценка смещения нуля x, y, z.
    GyroscopeUncalibrated,
    /// Необработанный акселерометр: 6 значений, как у гироскопа.
    AccelerometerUncalibrated,
    /// Датчик производителя, найденный по строковому типу (`ASensor_getStringType`), например
    /// `qti.sensor.light_rear`. Значения пишутся все 16, как отдала платформа.
    Vendor { string_type: String },
}

impl RawSensorKind {
    /// Сколько значений события осмысленно у этого вида. `None` — неизвестно (датчик производителя):
    /// тогда сохраняются все [`RAW_SENSOR_MAX_VALUES`].
    pub fn known_value_count(&self) -> Option<usize> {
        match self {
            Self::Accelerometer => Some(3),
            Self::GyroscopeUncalibrated | Self::AccelerometerUncalibrated => Some(6),
            Self::Vendor { .. } => None,
        }
    }

    /// Короткое имя для логов, ошибок и имён потоков.
    pub fn label(&self) -> String {
        match self {
            Self::Accelerometer => "accelerometer".to_owned(),
            Self::GyroscopeUncalibrated => "gyroscope_uncalibrated".to_owned(),
            Self::AccelerometerUncalibrated => "accelerometer_uncalibrated".to_owned(),
            Self::Vendor { string_type } => format!("vendor:{string_type}"),
        }
    }
}

/// Запрос подписки на датчик сцены.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSensorRequest {
    pub kind: RawSensorKind,
    pub rate: RawSensorRate,
    /// Сколько отсчётов держит кольцо подписки. Считается из конфига: [`Self::continuous`], [`Self::on_change`].
    pub ring_capacity: NonZeroUsize,
}

impl RawSensorRequest {
    /// Непрерывный датчик на частоте `rate` с историей `retained` (ёмкость — как у гироскопа, с запасом на дрожание).
    pub fn continuous(kind: RawSensorKind, rate: SensorRate, retained: Duration) -> Self {
        Self {
            kind,
            rate: RawSensorRate::Hertz(rate),
            ring_capacity: rate.ring_capacity(retained),
        }
    }

    /// Датчик «по изменению»: частота не задаётся, кольцо — на `ring_capacity` отсчётов.
    pub fn on_change(kind: RawSensorKind, ring_capacity: NonZeroUsize) -> Self {
        Self {
            kind,
            rate: RawSensorRate::PlatformDefault,
            ring_capacity,
        }
    }
}

/// Один отсчёт датчика сцены: метка и до [`RAW_SENSOR_MAX_VALUES`] значений «как есть».
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RawSensorSample {
    /// Метка датчика (`CLOCK_BOOTTIME`).
    pub time: BoottimeNanos,
    values: [f32; RAW_SENSOR_MAX_VALUES],
    value_count: u8,
}

impl RawSensorSample {
    /// Собирает отсчёт из значений события. Лишнее сверх [`RAW_SENSOR_MAX_VALUES`] отбрасывается,
    /// неиспользуемый хвост заполняется нулями (чтобы одинаковые события давали одинаковые отсчёты).
    pub fn from_values(time: BoottimeNanos, values: &[f32]) -> Self {
        let count = values.len().min(RAW_SENSOR_MAX_VALUES);
        let mut stored = [0.0_f32; RAW_SENSOR_MAX_VALUES];
        stored[..count].copy_from_slice(&values[..count]);
        Self {
            time,
            values: stored,
            // count ≤ 16, поэтому в u8 помещается всегда.
            value_count: u8::try_from(count).unwrap_or(u8::MAX),
        }
    }

    /// Значения события: ровно столько, сколько записано при создании. Счётчик из чужого JSON,
    /// больший [`RAW_SENSOR_MAX_VALUES`], обрезается до массива, а не паникует.
    pub fn values(&self) -> &[f32] {
        &self.values[..usize::from(self.value_count).min(RAW_SENSOR_MAX_VALUES)]
    }
}

impl RingSample for RawSensorSample {
    fn time(&self) -> BoottimeNanos {
        self.time
    }

    fn is_finite(&self) -> bool {
        // Проверяются только записанные значения: нули хвоста не в счёт.
        self.values().iter().all(|value| value.is_finite())
    }
}

/// Почему датчик сцены не запустился. Три случая различимы: вызывающему они нужны по-разному
/// (нет датчика — записать в сцену «нет»; уже идёт — ошибка порядка вызовов; сбой — ошибка сцены).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RawSensorStartError {
    #[error("на телефоне нет датчика {sensor}")]
    SensorAbsent { sensor: String },
    #[error("датчик {sensor} уже запущен этим источником")]
    AlreadyRunning { sensor: String },
    #[error("сбой платформы при запуске датчика {sensor}: {reason}")]
    PlatformFailure { sensor: String, reason: String },
}

/// Работающая подписка на датчик сцены. Датчик выключается и его поток уходит, когда подписка уничтожена
/// (`Drop` или явный [`Self::stop`]).
pub struct RawSensorSubscription {
    ring: Arc<SampleRing<RawSensorSample>>,
    description: RawSensorDescription,
    _stop_on_drop: Box<dyn Send>,
}

impl RawSensorSubscription {
    /// `stop_on_drop` — объект источника, чей `Drop` останавливает датчик.
    pub fn new(
        ring: Arc<SampleRing<RawSensorSample>>,
        description: RawSensorDescription,
        stop_on_drop: Box<dyn Send>,
    ) -> Self {
        Self {
            ring,
            description,
            _stop_on_drop: stop_on_drop,
        }
    }

    /// Описание датчика как есть из платформы (пишется в сцену один раз).
    pub fn description(&self) -> &RawSensorDescription {
        &self.description
    }

    /// Читатель с самого старого отсчёта в кольце и дальше.
    pub fn reader_from_oldest(&self) -> RingReader<RawSensorSample> {
        self.ring.reader_from_oldest()
    }

    /// Читатель с первого отсчёта, чья метка не раньше `from` (запас до метки первого кадра сцены).
    pub fn reader_from_time(&self, from: BoottimeNanos) -> RingReader<RawSensorSample> {
        self.ring.reader_from_time(from)
    }

    /// Читатель «с этого момента».
    pub fn reader_from_now(&self) -> RingReader<RawSensorSample> {
        self.ring.reader_from_now()
    }

    /// Счётчики подписки: принято, вытеснено, отброшено (в том числе `rejected_non_finite`).
    pub fn stats(&self) -> RingStats {
        self.ring.stats()
    }

    /// Останавливает датчик сейчас (то же, что уничтожить подписку).
    pub fn stop(self) {
        drop(self);
    }
}

/// Источник датчиков сцены. Отдельный трейт рядом с [`crate::motion::MotionSource`]: его реализуют
/// только оболочка телефона и подставной источник, остальные реализации `MotionSource` не затронуты.
pub trait SceneSensorSource: Send + Sync {
    /// Запросы на все датчики, которые нужны сцене по настройкам (частоты, ёмкости, список строковых
    /// типов датчиков производителя — из конфига оболочки). Потребитель открывает каждый и пишет в сцену
    /// и описание, и «датчика нет».
    fn scene_sensor_requests(&self) -> Vec<RawSensorRequest>;

    /// Запускает датчик. Пока подписка жива — датчик включён; пока никто не подписан — ничего не запущено.
    fn start_raw_sensor(&self, request: RawSensorRequest) -> Result<RawSensorSubscription, RawSensorStartError>;
}
