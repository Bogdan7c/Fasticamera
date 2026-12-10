//! Запуск датчиков движения для стабилизатора с явным исходом.
//!
//! Раньше результат `start_gyro()/start_gravity()` превращался в `Option` через `.ok()`: отказ платформы
//! становился неотличим от «датчик не нужен». Здесь исход типизирован ([`MotionSourceStart`]), причина
//! сводится к `Copy`-перечислению для диагностики, а полный текст остаётся рядом для журнала.

use std::num::NonZeroU32;
use std::time::Duration;

use shell_contract::gravity::GravitySubscription;
use shell_contract::motion::{GyroRequest, GyroSubscription, MotionSource, SensorRate, SensorSourceError};

use crate::viewfinder::stabilizer_health::{SensorStartState, SensorUnavailableReason};

/// Частота гироскопа (запас поверх 402 Гц датчика с окном 5 с, как в `MotionBridge`).
const GYRO_RATE_HZ: u32 = 400;
const GYRO_RETAINED: Duration = Duration::from_secs(5);

/// Запрос гироскопа, которым стабилизатор открывает собственную подписку.
pub(in crate::vulkan_backend::camera) fn gyro_request() -> GyroRequest {
    GyroRequest {
        rate: SensorRate::new(NonZeroU32::new(GYRO_RATE_HZ).unwrap_or(NonZeroU32::MIN)),
        retained: GYRO_RETAINED,
    }
}

/// Исход попытки запустить датчик движения.
pub(in crate::vulkan_backend::camera) enum MotionSourceStart<Subscription> {
    /// Датчик запущен; подписка держит его включённым.
    Started(Subscription),
    /// Датчик не запущен: причина для диагностики и полный текст для журнала.
    Unavailable {
        reason: SensorUnavailableReason,
        detail: String,
    },
}

impl<Subscription> MotionSourceStart<Subscription> {
    /// Состояние датчика после этого исхода (для снимка диагностики).
    pub(in crate::vulkan_backend::camera) fn state(&self) -> SensorStartState {
        match self {
            Self::Started(_) => SensorStartState::Started,
            Self::Unavailable { reason, .. } => SensorStartState::Unavailable(*reason),
        }
    }

    /// Исход без источника датчиков: запускать нечем.
    fn no_motion_source() -> Self {
        Self::Unavailable {
            reason: SensorUnavailableReason::NoMotionSource,
            detail: "источник датчиков движения не передан видеопути".to_owned(),
        }
    }

    fn from_error(error: &SensorSourceError) -> Self {
        let reason = match error {
            SensorSourceError::SensorAbsent { .. } => SensorUnavailableReason::SensorAbsent,
            SensorSourceError::AlreadyRunning { .. } => SensorUnavailableReason::AlreadyRunning,
            SensorSourceError::PlatformFailure { .. } => SensorUnavailableReason::PlatformFailure,
        };
        Self::Unavailable {
            reason,
            detail: error.to_string(),
        }
    }
}

/// Запускает гироскоп; отсутствие источника и ошибка платформы различимы в исходе.
pub(in crate::vulkan_backend::camera) fn start_gyro(
    source: Option<&dyn MotionSource>,
    request: GyroRequest,
) -> MotionSourceStart<GyroSubscription> {
    let Some(source) = source else {
        return MotionSourceStart::no_motion_source();
    };
    match source.start_gyro(request) {
        Ok(subscription) => MotionSourceStart::Started(subscription),
        Err(error) => MotionSourceStart::from_error(&error),
    }
}

/// Запускает датчик гравитации (вертикаль для режимов с горизонтом).
pub(in crate::vulkan_backend::camera) fn start_gravity(
    source: Option<&dyn MotionSource>,
) -> MotionSourceStart<GravitySubscription> {
    let Some(source) = source else {
        return MotionSourceStart::no_motion_source();
    };
    match source.start_gravity() {
        Ok(subscription) => MotionSourceStart::Started(subscription),
        Err(error) => MotionSourceStart::from_error(&error),
    }
}

/// Пишет в журнал отказ датчика, когда исход изменился (повторный одинаковый отказ при ежекадровой
/// повторной попытке журнал не засоряет; счётчики при этом считают каждую попытку).
pub(in crate::vulkan_backend::camera) fn warn_if_start_state_changed(
    sensor: &'static str,
    previous: SensorStartState,
    next: SensorStartState,
    detail: &str,
) {
    if previous != next && next.is_unavailable() {
        tracing::warn!(
            target: "fasticamera::render::vulkan",
            sensor,
            ?next,
            detail,
            "датчик для видеостабилизации не запустился: стабилизация работает без него"
        );
    }
}
