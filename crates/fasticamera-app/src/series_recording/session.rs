//! Сборка записи серий: подписка гироскопа, рекордер, рабочий начала серий, плашка, сервис затвора.
//!
//! Порядок жизни (его держит composition root):
//! 1. [`attach_lossless`] — ДО старта камеры: пул буферов камеры должен вырасти на очередь рекордера;
//! 2. [`RawSeriesSession::start`] — после создания потока (камера может стартовать до или после);
//! 3. сессия живёт всё время процесса: гироскоп включён постоянно (серия смотрит в прошлое кадра), плашка
//!    показывает статус, затвор пишет серии.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use raw_frame_stream::{LosslessFrames, RawFrameStream};
use raw_series::RecordingEnvironment;
use raw_series_recorder::{
    FrameBytesPort, FramesStoragePort, FreeSpacePort, RecorderParts, RecorderStartError, SeriesRecorder,
    StreamLossPort, WallClockPort,
};
use shell_contract::motion::{GyroRequest, GyroSubscription, MotionSource};
use shell_contract::operator_prompt::OperatorPromptService;
use shell_contract::thermal::ThermalSource;

use super::begin_worker::{BeginWorker, SeriesRecorderPort};
use super::capture_service::{RawSeriesCaptureService, RawSeriesMonitor, SeriesLengthSource};
use super::config::{RawSeriesRuntimeConfig, ScenarioTuning};
use super::plate_presenter::{PlatePresenter, PresenterParts, RefusalNotes};
use super::prompts::{PlateAwarePrompts, PlateOwnership};
use crate::build_info::BuildInfo;
use crate::camera_screen_capture::CaptureCompletionSlot;
use crate::camera_screen_service::SilentShutterSound;
use crate::capture_backend::{CaptureBackend, RealBackendParts};
use crate::device_config::DeviceConfig;

/// Подключает потребителя «ни одного молча» к потоку (приём выключен, пока серии нет). Звать ДО старта камеры.
pub fn attach_lossless(stream: &RawFrameStream, config: &RawSeriesRuntimeConfig) -> LosslessFrames {
    stream.attach_lossless_consumer(config.recorder.queue_plan())
}

/// Строки окружения для манифеста серии: сборка и телефон.
pub fn environment_of(build: &BuildInfo, device: &DeviceConfig) -> RecordingEnvironment {
    let revision = build.git_revision.unwrap_or("без ревизии");
    let make = device.make.as_deref().unwrap_or("неизвестный производитель");
    let model = device.model.as_deref().unwrap_or("неизвестная модель");
    RecordingEnvironment {
        app_build: format!("fasticamera {} ({revision}, {}, rec)", build.crate_version, build.abi),
        device: format!("{make} {model}"),
    }
}

/// Что нужно сборке.
pub struct SessionParts {
    pub config: RawSeriesRuntimeConfig,
    pub lossless: LosslessFrames,
    pub stream_loss: Arc<dyn StreamLossPort>,
    pub motion: Arc<dyn MotionSource>,
    pub gyro_request: GyroRequest,
    pub thermal: Arc<dyn ThermalSource>,
    /// Платформенный сервис плашки (без обёртки: это показы плашки записи).
    pub platform_prompts: Arc<dyn OperatorPromptService>,
    pub series_length: Arc<dyn SeriesLengthSource>,
    pub environment: RecordingEnvironment,
    pub frame_bytes: Box<dyn FrameBytesPort>,
    pub free_space: Arc<dyn FreeSpacePort>,
    pub wall_clock: Arc<dyn WallClockPort>,
    pub frames_storage: Arc<dyn FramesStoragePort>,
}

/// Почему запись серий не поднялась.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("каталог серий {path} не создан: {source}")]
    SeriesRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("гироскоп не включён: {0}")]
    Gyro(String),
    #[error("рекордер не запущен: {0}")]
    Recorder(#[from] RecorderStartError),
    #[error("поток {name} не создан: {source}")]
    Thread {
        name: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// Вход к рекордеру для сценария adb: тот же рабочий и та же ручка, что у затвора.
#[derive(Clone)]
pub struct RecAccess {
    pub worker: Arc<BeginWorker>,
    pub recorder: Arc<dyn SeriesRecorderPort>,
    pub refusals: Arc<RefusalNotes>,
    /// Сроки и допуски сценария adb.
    pub tuning: ScenarioTuning,
}

/// Живая запись серий процесса.
pub struct RawSeriesSession {
    access: RecAccess,
    capture_service: Arc<RawSeriesCaptureService>,
    completion_slot: Arc<CaptureCompletionSlot>,
    scenario_prompts: Arc<PlateAwarePrompts>,
    // Поля ниже нужны только своим `Drop` (остановка потоков, выключение датчика); порядок — порядок остановки.
    _presenter: PlatePresenter,
    _gyro: Mutex<GyroSubscription>,
}

impl RawSeriesSession {
    /// Создаёт каталог серий, включает гироскоп и запускает рекордер, рабочего и плашку.
    pub fn start(parts: SessionParts) -> Result<Self, SessionError> {
        let series_root = parts.config.series_root();
        std::fs::create_dir_all(&series_root).map_err(|source| SessionError::SeriesRoot {
            path: series_root.clone(),
            source,
        })?;
        let gyro = parts
            .motion
            .start_gyro(parts.gyro_request)
            .map_err(|error| SessionError::Gyro(error.to_string()))?;
        let recorder = Arc::new(SeriesRecorder::start(RecorderParts {
            lossless: parts.lossless,
            series_root: series_root.clone(),
            config: parts.config.recorder.clone(),
            environment: parts.environment,
            frame_bytes: parts.frame_bytes,
            free_space: Arc::clone(&parts.free_space),
            wall_clock: parts.wall_clock,
            stream_loss: parts.stream_loss,
            frames_storage: parts.frames_storage,
            motion: Arc::clone(gyro.ring()),
            thermal: parts.thermal,
        })?);
        let recorder_port: Arc<dyn SeriesRecorderPort> = recorder;
        let worker =
            Arc::new(
                BeginWorker::start(Arc::clone(&recorder_port)).map_err(|source| SessionError::Thread {
                    name: "begin-worker",
                    source,
                })?,
            );
        let ownership = Arc::new(PlateOwnership::default());
        let refusals = Arc::new(RefusalNotes::default());
        let presenter = PlatePresenter::start(PresenterParts {
            recorder: Arc::clone(&recorder_port),
            free_space: parts.free_space,
            series_root,
            prompts: Arc::clone(&parts.platform_prompts),
            ownership: Arc::clone(&ownership),
            refusals: Arc::clone(&refusals),
            config: parts.config.plate,
        })
        .map_err(|source| SessionError::Thread { name: "plate", source })?;
        let completion_slot = Arc::new(CaptureCompletionSlot::default());
        let capture_service = Arc::new(RawSeriesCaptureService::new(
            Arc::clone(&worker),
            parts.series_length,
            Arc::clone(&completion_slot),
            Arc::clone(&refusals),
        ));
        Ok(Self {
            access: RecAccess {
                worker,
                recorder: recorder_port,
                refusals,
                tuning: parts.config.scenario,
            },
            capture_service,
            completion_slot,
            scenario_prompts: Arc::new(PlateAwarePrompts::new(parts.platform_prompts, ownership)),
            _presenter: presenter,
            _gyro: Mutex::new(gyro),
        })
    }

    /// Набор «кто снимает» для экрана: затвор пишет серии (звук затвора тихий: плашка и так показывает старт).
    pub fn capture_backend(&self) -> CaptureBackend {
        CaptureBackend::real(RealBackendParts {
            service: Arc::clone(&self.capture_service) as _,
            completion_slot: Arc::clone(&self.completion_slot),
            shutter_sound: Arc::new(SilentShutterSound::default()),
            monitor: Arc::new(RawSeriesMonitor::new(self.capture_service.accepted_counter())),
        })
    }

    /// Сервис затвора REC как контракт экрана (для сквозных тестов и сборок без `CaptureBackend`).
    pub fn capture_service(&self) -> Arc<dyn crate::camera_screen_capture::CaptureService> {
        Arc::clone(&self.capture_service) as _
    }

    /// Адрес ответов экрану: экран подключает сюда свой канал входа.
    pub fn completion_slot(&self) -> &Arc<CaptureCompletionSlot> {
        &self.completion_slot
    }

    /// Сервис подсказок для сценариев: чужие показы заглушают плашку записи до очистки.
    pub fn scenario_prompts(&self) -> Arc<dyn OperatorPromptService> {
        Arc::clone(&self.scenario_prompts) as _
    }

    /// Вход рекордера для сценария adb.
    pub fn access(&self) -> RecAccess {
        self.access.clone()
    }
}
