//! Ручка рекордера: граница, которую видят экран, затвор и сценарий adb.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use raw_frame_stream::LosslessFrames;
use raw_series::RecordingEnvironment;
use shell_contract::motion::MotionRing;
use shell_contract::thermal::ThermalSource;

use crate::config::{RecorderConfig, RecorderConfigError};
use crate::ports::{FrameBytesPort, FramesStoragePort, FreeSpacePort, StreamLossPort, WallClockPort};
use crate::request::{BeginOutcome, SeriesRequest, UnavailableReason};
use crate::status::{RecorderStatus, SharedState};
use crate::worker::{Command, RecorderContext, run};

/// Имя потока записи (видно в отладчике и списке потоков процесса).
const RECORDER_THREAD_NAME: &str = "fasticamera-raw-series";

/// Всё, что рекордеру дают снаружи при создании.
pub struct RecorderParts {
    /// Потребитель очереди «ни одного молча». Подключается ДО `begin_stream` по плану
    /// [`RecorderConfig::queue_plan`]; порядок в приложении: attach → begin_stream → начало серии.
    pub lossless: LosslessFrames,
    /// Каталог, в котором рекордер создаёт каталоги серий (создаётся при первой серии).
    pub series_root: PathBuf,
    pub config: RecorderConfig,
    /// Сборка и устройство — идут в манифест каждой серии.
    pub environment: RecordingEnvironment,
    pub frame_bytes: Box<dyn FrameBytesPort>,
    pub free_space: Arc<dyn FreeSpacePort>,
    pub wall_clock: Arc<dyn WallClockPort>,
    pub stream_loss: Arc<dyn StreamLossPort>,
    pub frames_storage: Arc<dyn FramesStoragePort>,
    /// Гироскоп. Подписку на датчик держит приложение всё время жизни рекордера.
    pub motion: Arc<MotionRing>,
    pub thermal: Arc<dyn ThermalSource>,
}

/// Рекордер не запустился.
#[derive(Debug, thiserror::Error)]
pub enum RecorderStartError {
    #[error("недопустимые параметры рекордера: {0}")]
    InvalidConfig(#[from] RecorderConfigError),
    #[error("поток записи не создан: {0}")]
    ThreadSpawn(#[source] io::Error),
}

/// Вход в рекордер.
pub struct SeriesRecorder;

impl SeriesRecorder {
    /// Запускает поток записи. Рекордер ждёт команду `begin`; приём кадров выключен, пока серии нет.
    pub fn start(parts: RecorderParts) -> Result<RecorderHandle, RecorderStartError> {
        parts.config.validate()?;
        let shared = Arc::new(SharedState::new());
        let context = RecorderContext {
            lossless: parts.lossless,
            series_root: parts.series_root,
            config: parts.config,
            environment: parts.environment,
            frame_bytes: parts.frame_bytes,
            free_space: parts.free_space,
            wall_clock: parts.wall_clock,
            stream_loss: parts.stream_loss,
            frames_storage: parts.frames_storage,
            motion: parts.motion,
            thermal: parts.thermal,
            shared: Arc::clone(&shared),
        };
        let (commands, receiver) = channel();
        let thread = std::thread::Builder::new()
            .name(RECORDER_THREAD_NAME.to_owned())
            .spawn(move || run(context, receiver))
            .map_err(RecorderStartError::ThreadSpawn)?;
        Ok(RecorderHandle {
            commands,
            shared,
            thread: Some(thread),
        })
    }
}

/// Ручка рекордера. Уничтожение ручки отменяет идущую серию, возвращает кадры камере и
/// останавливает поток записи.
pub struct RecorderHandle {
    commands: Sender<Command>,
    shared: Arc<SharedState>,
    thread: Option<JoinHandle<()>>,
}

impl RecorderHandle {
    /// Начинает серию и ждёт, пока она станет настоящей: первый кадр получен, каталог создан
    /// (ответ `Started`) либо названа причина отказа. Блокирует вызывающего не дольше
    /// `first_frame_timeout_ms`; из потока интерфейса звать при остановленной камере не стоит.
    ///
    /// Отказ не меняет состояние рекордера: итог прошлой серии цел, приём выключен, кадр возвращён.
    pub fn begin(&self, request: SeriesRequest) -> BeginOutcome {
        if let Err(message) = request.validate() {
            return BeginOutcome::Unavailable(UnavailableReason::InvalidRequest(message));
        }
        if !self.shared.try_claim() {
            return BeginOutcome::Busy;
        }
        let (reply, answer) = channel();
        if self.commands.send(Command::Begin { request, reply }).is_err() {
            self.shared.release_without_series();
            return BeginOutcome::Unavailable(UnavailableReason::RecorderStopped);
        }
        answer.recv().unwrap_or_else(|_| {
            // Поток записи умер, не ответив: освобождаем рекордер, чтобы статус не завис на «идёт».
            self.shared.release_without_series();
            BeginOutcome::Unavailable(UnavailableReason::RecorderStopped)
        })
    }

    /// Текущее состояние: идёт запись или итог последней серии.
    pub fn status(&self) -> RecorderStatus {
        self.shared.status()
    }

    /// Просит отменить идущую серию (исход «Cancelled», записанное остаётся). Без серии — не делает ничего.
    /// Возвращается сразу; закрытие серии видно по `status()` и `wait_idle`.
    pub fn cancel(&self) {
        self.shared.request_cancel();
    }

    /// Ждёт, пока рекордер освободится. `true` — свободен, `false` — вышло время.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        self.shared.wait_idle(timeout)
    }
}

impl Drop for RecorderHandle {
    fn drop(&mut self) {
        self.shared.request_cancel();
        // Поток мог уже закончиться (паника): тогда отправка не удастся, а присоединение сообщит причину.
        if self.commands.send(Command::Shutdown).is_err() {
            tracing::debug!("рекордер серий: поток записи уже остановлен");
        }
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("рекордер серий: поток записи завершился паникой");
        }
    }
}
