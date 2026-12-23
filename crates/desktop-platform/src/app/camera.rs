//! Камера настольной сборки: бэкенд источника кадров (`sim-08`) или честное «камеры нет» (FR115).
//!
//! Без источника приложение получает настоящую фабрику бэкенда, которая отказывает: движок камеры видит отказ
//! платформы (`BackendUnavailable`), экран показывает «Camera unavailable» — ровно то, что он показал бы на телефоне
//! без камеры. Ничего не подделывается: ни кадров, ни фактов.
//!
//! С источником ([`camera_source::CameraSource`]) фабрика бэкенда — его: кадры идут в потоки сборки, память под них
//! — буферы видеокарты ([`super::frame_memory`]). Что именно источник играет (сцену или живую камеру), настольная
//! сборка не знает.
//!
//! Импортёр кадров рендеру обязателен при каждом присоединении поверхности, даже без камеры. Импортёр
//! [`AbsentCameraImporter`] создаётся, но кадр не импортирует никогда: раз камеры нет, кадров быть не может, и
//! пришедший кадр — ошибка с названной причиной, а не тихая подстановка.

use std::sync::Arc;

use camera_android::{BackendDiagnostics, CpuAccessProbe};
use camera_core::backend::{BackendFactory, BackendFailure};
use camera_core::white::WhiteStart;
use camera_source::{CameraSource, FrameMemory, SourceFrames};
use fasticamera::app_assembly::{
    CameraPlatform, CameraPlatformParts, CameraPlatformRequest, DualCameraSupport, SceneCameraSupport,
};
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use raw_frame_stream::RawFrameLease;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, CameraImporterFactory, SubmissionSerial};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Почему камеры нет: одна строка для отказа фабрики, импортёра и журнала прогона.
pub const NO_CAMERA_ON_DESKTOP: &str = "камеры на ПК нет: источник кадров (sim-08) при запуске не задан";

/// Сколько записей держит диагностика бэкенда камеры (как у стенда ПК: событий нет, место — на одну-две ошибки).
const BACKEND_DIAGNOSTICS_CAPACITY: usize = 4;

/// Откуда настольная сборка берёт камеру.
pub enum DesktopCameraFeed {
    /// Источника нет.
    Absent,
    /// Источник кадров и память под них.
    Source {
        /// Кто играет кадры.
        source: Arc<dyn CameraSource>,
        /// Буферы видеокарты под кадры.
        memory: Arc<dyn FrameMemory>,
        /// Открывать белую или продолжать ту, что велась при записи.
        white_start: WhiteStart,
    },
}

/// Камера настольной сборки.
pub struct DesktopCameraPlatform {
    journal: RunJournal,
    feed: DesktopCameraFeed,
}

impl DesktopCameraPlatform {
    /// Камера из `feed`; каждое обращение к ней пишется в журнал прогона.
    pub fn new(journal: RunJournal, feed: DesktopCameraFeed) -> Self {
        Self { journal, feed }
    }
}

impl CameraPlatform for DesktopCameraPlatform {
    fn backend_parts(self: Box<Self>, request: CameraPlatformRequest<'_>) -> CameraPlatformParts {
        let Self { journal, feed } = *self;
        let (factory, dual_camera, white_start) = match feed {
            // Потоки кадров сборки остаются без производителя: камеры, которая их наполняла бы, нет.
            DesktopCameraFeed::Absent => (
                absent_backend_factory(journal),
                DualCameraSupport::Absent,
                WhiteStart::AppLaunch,
            ),
            DesktopCameraFeed::Source {
                source,
                memory,
                white_start,
            } => {
                journal.record(
                    StubService::Source,
                    "backend",
                    &source.describe().title,
                    StubOutcome::Accepted,
                );
                let frames = SourceFrames {
                    primary: request.primary_frames,
                    secondary: request.secondary_frames,
                    memory,
                };
                (source.backend(frames), DualCameraSupport::Wired, white_start)
            }
        };
        CameraPlatformParts {
            factory,
            diagnostics: Arc::new(BackendDiagnostics::new(BACKEND_DIAGNOSTICS_CAPACITY)),
            // Проба чтения кадра процессором — сценарий телефона: на ПК она не взводится.
            cpu_access_probe: CpuAccessProbe::disarmed(),
            dual_camera,
            white_start,
            // Записывать сцену с симулятора нечем и незачем: он сам играет записанное.
            scene: SceneCameraSupport::Absent,
        }
    }
}

/// Фабрика бэкенда без камеры: отказ платформы с названной причиной.
fn absent_backend_factory(journal: RunJournal) -> BackendFactory {
    Box::new(move |_events| {
        journal.record(
            StubService::Camera,
            "open_backend",
            NO_CAMERA_ON_DESKTOP,
            StubOutcome::Unsupported,
        );
        Err(BackendFailure {
            operation: "desktop_camera_open",
            code: 0,
            detail: NO_CAMERA_ON_DESKTOP.to_owned(),
        })
    })
}

/// Фабрика импортёра для рендера настольной сборки без источника.
pub fn absent_camera_importer_factory() -> CameraImporterFactory {
    Box::new(|_context| Ok(Box::new(AbsentCameraImporter)))
}

/// Импортёр без камеры: создаётся (рендер без него не присоединит поверхность), кадров не импортирует.
struct AbsentCameraImporter;

impl CameraFrameImporter for AbsentCameraImporter {
    fn import_frame(
        &mut self,
        _lease: &RawFrameLease,
        _submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        Err(CameraImportError::Platform(NO_CAMERA_ON_DESKTOP.to_owned()))
    }

    fn retire_completed(&mut self, _completed: SubmissionSerial) {}

    fn release_all_imports_gpu_idle(&mut self) {}

    fn imports_alive(&self) -> usize {
        0
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        ImportCacheCounters::default()
    }
}
