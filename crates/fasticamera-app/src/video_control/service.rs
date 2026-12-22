//! Долгоживущий владелец рекордера и его рабочего потока: служба переживает переустановку экрана.

use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use shell_contract::turns::{self, Wait};
use thiserror::Error;

use super::config::{AppPresence, VideoControlTiming};
use super::driver::VideoRecorderDriver;
use super::port::VideoControlPort;
use super::shared::{ControlShared, VideoControlHealth};
use crate::camera_screen_video::VideoPortContext;

const LOG_TARGET: &str = "fasticamera::video_control";
const WORKER_THREAD_NAME: &str = "fasticamera-video-control";
/// Шаг ожидания завершения потока при выключении (ожидание ограничено `shutdown_wait`).
const SHUTDOWN_POLL_STEP: Duration = Duration::from_millis(5);

/// Поток службы не запустился.
#[derive(Debug, Error)]
#[error("поток {WORKER_THREAD_NAME} не запустился: {source}")]
pub struct VideoControlSpawnError {
    #[from]
    source: std::io::Error,
}

/// Чем закончилось выключение службы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoControlShutdown {
    /// Поток доисполнил команды, сохранил активную запись и вышел.
    Finished,
    /// Поток упал паникой (раньше или во время выключения).
    WorkerPanicked,
    /// Поток не уложился в `shutdown_wait`: его больше не ждём (он доработает сам), владелец свободен.
    TimedOut,
    /// Служба уже выключена.
    AlreadyStopped,
}

/// Наблюдение за службой из другого потока (прогон сцены на ПК): только чтение снимков.
#[cfg(not(target_os = "android"))]
#[derive(Clone)]
pub(crate) struct VideoStateProbe(Arc<ControlShared>);

#[cfg(not(target_os = "android"))]
impl VideoStateProbe {
    pub(crate) fn recording_state(&self) -> video_contract::RecordingState {
        self.0.published_recording_state()
    }

    pub(crate) fn preview_hold(&self) -> super::shared::PreviewHold {
        self.0.preview_hold()
    }

    pub(crate) fn is_preview_settled_armed(&self) -> bool {
        self.0.is_preview_settled_armed()
    }
}

/// Служба видеозаписи: один рекордер и один рабочий поток на всё приложение.
///
/// Экран подключается к ней [`Self::attach_screen`] при каждой установке; запись не принадлежит экрану и не
/// прерывается его переустановкой. Настоящее выключение ([`Self::shutdown`] или `Drop`) просит поток
/// доисполнить команды и финализировать запись штатным путём, а ждёт его ограниченное время.
pub struct VideoControlService {
    shared: Arc<ControlShared>,
    worker: Option<JoinHandle<()>>,
    shutdown_wait: Duration,
}

impl VideoControlService {
    /// Запускает рабочий поток службы.
    pub fn spawn(
        mut driver: VideoRecorderDriver,
        initial_context: VideoPortContext,
        timing: VideoControlTiming,
    ) -> Result<Self, VideoControlSpawnError> {
        driver.apply_timing(&timing);
        let shared = Arc::new(ControlShared::new(initial_context));
        let worker_shared = Arc::clone(&shared);
        let worker = turns::spawn(thread::Builder::new().name(WORKER_THREAD_NAME.to_owned()), move || {
            super::worker::run(worker_shared, driver, timing)
        })?;
        Ok(Self {
            shared,
            worker: Some(worker),
            shutdown_wait: timing.shutdown_wait,
        })
    }

    /// Подключает свежий экран; прежний экран отключается (его команды отклоняются как `ScreenDetached`).
    pub fn attach_screen(&self) -> VideoControlPort {
        VideoControlPort::new(Arc::clone(&self.shared), self.shared.attach_screen())
    }

    /// Приложение свернули или вернули на экран.
    pub fn set_app_presence(&self, presence: AppPresence) {
        self.shared.set_presence(presence);
    }

    /// Здоровье рабочего потока (для диагностики).
    pub fn health(&self) -> VideoControlHealth {
        self.shared.health()
    }

    /// Состояние записи по последнему снимку службы: пока не `Idle`, файл ещё пишется или дописывается
    /// (финализация идёт на потоке службы, снимок обновится после неё).
    pub fn recording_state(&self) -> video_contract::RecordingState {
        self.shared.published_recording_state()
    }

    /// Держит ли служба камеру под взводом превью видео: порядок паузы отпускает камеру только после снятия.
    pub fn preview_hold(&self) -> super::shared::PreviewHold {
        self.shared.preview_hold()
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn state_probe(&self) -> VideoStateProbe {
        VideoStateProbe(Arc::clone(&self.shared))
    }

    /// Выключает службу: команды доисполняются, активная запись сохраняется, ожидание ограничено.
    pub fn shutdown(mut self) -> VideoControlShutdown {
        self.stop_worker()
    }

    fn stop_worker(&mut self) -> VideoControlShutdown {
        let Some(worker) = self.worker.take() else {
            return VideoControlShutdown::AlreadyStopped;
        };
        self.shared.request_shutdown();
        // В пошаговом режиме ожидание уступает ход: иначе рабочий поток не смог бы дойти до выхода.
        let wait = Wait::begin_limited(self.shutdown_wait);
        while !worker.is_finished() {
            if wait.expired() {
                tracing::error!(target: LOG_TARGET, wait = ?self.shutdown_wait, "служба видеозаписи не завершилась вовремя");
                return VideoControlShutdown::TimedOut;
            }
            wait.pause(SHUTDOWN_POLL_STEP);
        }
        match worker.join() {
            Ok(()) if self.shared.health() == VideoControlHealth::Panicked => VideoControlShutdown::WorkerPanicked,
            Ok(()) => VideoControlShutdown::Finished,
            // Паника перехватывается в `worker::run`; сюда попадаем, только если упал сам перехват.
            Err(_payload) => VideoControlShutdown::WorkerPanicked,
        }
    }
}

impl Drop for VideoControlService {
    fn drop(&mut self) {
        let outcome = self.stop_worker();
        if outcome != VideoControlShutdown::AlreadyStopped {
            tracing::info!(target: LOG_TARGET, ?outcome, "служба видеозаписи выключена");
        }
    }
}
