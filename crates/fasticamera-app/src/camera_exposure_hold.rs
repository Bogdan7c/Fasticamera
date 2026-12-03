//! Пауза слежения автоэкспозиции на время раздела калибровки: «желаемое против принятого» (08d).
//!
//! Зеркалит [`crate::camera_white_hold`]: экран не шлёт одноразовых команд «замри»/«продолжай»,
//! а отвечает на запрос `ScreenState::exposure_tracking_hold()`, а приложение каждый кадр
//! сверяет желание с принятым движком и досылает разницу, пока она не принята.

use camera_screen::{ExposureTrackingHold, ScreenCameraIntent};

use crate::camera_screen_effects::{CameraIntentOutcome, CameraIntentPort};

const LOG_TARGET: &str = "fasticamera::camera_screen::exposure";

/// Счётчики доставки паузы автоэкспозиции.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExposureHoldCounters {
    /// Желания, принятые очередью движка (включая самое первое и повторы после отказов).
    pub accepted: u64,
    /// Отказы полной очереди: желание повторится на следующем кадре.
    pub queue_full: u64,
    /// Отказы «движок остановлен»: желание повторится (движок может вернуться), но ждать нечего.
    pub engine_stopped: u64,
    /// Отказы «движка нет»: то же.
    pub no_engine: u64,
}

/// Желаемое и принятое состояние паузы автоэкспозиции.
#[derive(Debug, Default)]
pub(crate) struct ExposureHoldLink {
    /// Что движок уже принял; `None` — ещё ничего не сообщали (экран мог смениться при живом движке).
    acknowledged: Option<ExposureTrackingHold>,
    /// Серия отказов уже записана в журнал: повтор на каждом кадре журнал не засоряет.
    failure_logged: bool,
    counters: ExposureHoldCounters,
}

impl ExposureHoldLink {
    pub(crate) fn counters(&self) -> ExposureHoldCounters {
        self.counters
    }

    /// Что движок принял последним (диагностика и тесты); `None` — ничего.
    pub(crate) fn acknowledged(&self) -> Option<ExposureTrackingHold> {
        self.acknowledged
    }

    /// Каждый кадр: приводит принятое к желаемому. Совпало — ничего не шлёт и почти ничего не стоит.
    pub(crate) fn drive(&mut self, desired: ExposureTrackingHold, camera: &dyn CameraIntentPort) {
        if self.acknowledged == Some(desired) {
            return;
        }
        match camera.deliver(ScreenCameraIntent::HoldExposureTracking(desired)) {
            CameraIntentOutcome::Sent(_) => {
                self.counters.accepted += 1;
                self.acknowledged = Some(desired);
                self.failure_logged = false;
            }
            CameraIntentOutcome::QueueFull => {
                self.counters.queue_full += 1;
                self.note_failure(desired, "очередь движка полна");
            }
            CameraIntentOutcome::EngineStopped => {
                self.counters.engine_stopped += 1;
                self.note_failure(desired, "движок остановлен");
            }
            CameraIntentOutcome::NoEngine => {
                self.counters.no_engine += 1;
                self.note_failure(desired, "движка нет");
            }
        }
    }

    /// Отказ: разница остаётся непринятой; в журнал — один раз на серию.
    fn note_failure(&mut self, desired: ExposureTrackingHold, reason: &'static str) {
        if !self.failure_logged {
            self.failure_logged = true;
            tracing::warn!(
                target: LOG_TARGET,
                ?desired,
                reason,
                "пауза автоэкспозиции не принята: повтор на следующем кадре"
            );
        }
    }
}
