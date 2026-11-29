//! Подключение записи серий к composition root (`shell_wiring`): две точки вызова в два шага.
//!
//! 1. [`attach`] — сразу после создания потока кадров и ДО старта камеры (очередь рекордера входит в план пула);
//! 2. [`RecAttachment::start`] — когда готовы сервисы оболочки и настройки: поднимает [`RawSeriesSession`] и отдаёт
//!    то, что подставляется вместо фото: набор «кто снимает» и сервис подсказок для сценариев.
//!
//! Отказ запуска не роняет приложение: затвор получает явный запасной фейк с причиной (`CaptureMode::FakeFallback`),
//! плашки записи нет, сценарий `raw-series` ответит «запись серий не поднялась».

use std::sync::Arc;

use raw_frame_stream::{LosslessFrames, RawFrameStream};
use shell_contract::motion::{GyroRequest, MotionSource};
use shell_contract::operator_prompt::OperatorPromptService;
use shell_contract::thermal::ThermalSource;

use super::capture_service::SeriesLengthSource;
use super::config::RawSeriesRuntimeConfig;
use super::ports::{LocalWallClock, PlatformFrameBytes, StatvfsFreeSpace};
use super::registry;
use super::session::{RawSeriesSession, SessionParts, attach_lossless, environment_of};
use crate::build_info::BuildInfo;
use crate::camera_screen_config::CameraScreenConfig;
use crate::capture_backend::{CaptureBackend, CaptureWiring};
use crate::device_config::DeviceConfig;
use crate::runtime_config::RuntimeConfig;
use raw_series_recorder::FileFramesStorage;

/// Очередь рекордера подключена к потоку; рекордер ещё не запущен.
pub struct RecAttachment {
    config: RawSeriesRuntimeConfig,
    lossless: LosslessFrames,
    stream: RawFrameStream,
}

/// Подключает очередь к потоку, если конфиг REC (секция `raw_series` есть). Иначе `None`: обычная сборка.
pub fn attach(config: &RuntimeConfig, stream: &RawFrameStream) -> Option<RecAttachment> {
    let section = config.raw_series()?;
    Some(RecAttachment {
        lossless: attach_lossless(stream, section),
        config: section.clone(),
        stream: stream.clone(),
    })
}

/// Сервисы оболочки и настройки, нужные рекордеру.
pub struct RecServices {
    pub motion: Arc<dyn MotionSource>,
    pub gyro_request: GyroRequest,
    pub thermal: Arc<dyn ThermalSource>,
    /// Платформенная плашка оператора (без обёртки).
    pub prompts: Arc<dyn OperatorPromptService>,
    pub series_length: Arc<dyn SeriesLengthSource>,
}

/// Что получает composition root вместо фото.
pub struct RecAssembly {
    /// Набор «кто снимает»: затвор пишет серии (или запасной фейк с причиной).
    pub capture: CaptureWiring,
    /// Сервис подсказок для сценариев и маршрутизатора (с правом на плашку); `None` — рекордер не поднялся.
    pub scenario_prompts: Option<Arc<dyn OperatorPromptService>>,
    /// Живая запись серий: её держит процесс до конца.
    pub session: Option<RawSeriesSession>,
}

impl RecAttachment {
    /// Запускает запись серий. Любой отказ — запасной фейк с причиной в логе и диагностике.
    pub fn start(self, services: RecServices, device: &DeviceConfig, screen: &CameraScreenConfig) -> RecAssembly {
        let parts = SessionParts {
            environment: environment_of(&BuildInfo::current(), device),
            frame_bytes: Box::new(PlatformFrameBytes::new(self.config.recorder.fence_timeout())),
            free_space: Arc::new(StatvfsFreeSpace),
            wall_clock: Arc::new(LocalWallClock),
            frames_storage: Arc::new(FileFramesStorage),
            stream_loss: Arc::new(self.stream),
            lossless: self.lossless,
            motion: services.motion,
            gyro_request: services.gyro_request,
            thermal: services.thermal,
            platform_prompts: services.prompts,
            series_length: services.series_length,
            config: self.config,
        };
        match RawSeriesSession::start(parts) {
            Ok(session) => {
                if !registry::install(session.access()) {
                    tracing::warn!(target: "fasticamera::series", "вход рекордера уже зарегистрирован: сценарий видит первый");
                }
                RecAssembly {
                    capture: CaptureWiring::Backend(session.capture_backend()),
                    scenario_prompts: Some(session.scenario_prompts()),
                    session: Some(session),
                }
            }
            Err(error) => RecAssembly {
                capture: CaptureWiring::Backend(CaptureBackend::fake_fallback(
                    screen,
                    format!("запись серий не поднялась: {error}"),
                )),
                scenario_prompts: None,
                session: None,
            },
        }
    }
}
