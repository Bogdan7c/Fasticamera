//! Камера настольной сборки в `sim-07`: её нет (FR115).
//!
//! Приложение получает настоящую фабрику бэкенда, которая честно отказывает: движок камеры видит отказ платформы
//! (`BackendUnavailable`), экран показывает «Camera unavailable» — ровно то, что он показал бы на телефоне без
//! камеры. Ничего не подделывается: ни кадров, ни фактов. Источник кадров сцены встанет за этот же шов в `sim-08`.
//!
//! Импортёр кадров рендеру обязателен при каждом присоединении поверхности, даже без камеры. Импортёр ПК
//! [`AbsentCameraImporter`] создаётся, но кадр не импортирует никогда: раз камеры нет, кадров быть не может, и
//! пришедший кадр — ошибка с названной причиной, а не тихая подстановка.

use std::sync::Arc;

use camera_android::{BackendDiagnostics, CpuAccessProbe};
use camera_core::backend::{BackendFactory, BackendFailure};
use fasticamera::app_assembly::{
    CameraPlatform, CameraPlatformParts, CameraPlatformRequest, DualCameraSupport, SceneCameraSupport,
};
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use raw_frame_stream::RawFrameLease;
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, CameraImporterFactory, SubmissionSerial};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Почему камеры нет: одна строка для отказа фабрики, импортёра и журнала прогона.
pub const NO_CAMERA_ON_DESKTOP: &str = "камеры на ПК нет: источник кадров сцены подключается в sim-08";

/// Сколько записей держит диагностика бэкенда камеры (как у стенда ПК: событий нет, место — на одну-две ошибки).
const BACKEND_DIAGNOSTICS_CAPACITY: usize = 4;

/// Камера настольной сборки: отказ платформы с названной причиной.
pub struct DesktopCameraPlatform {
    journal: RunJournal,
}

impl DesktopCameraPlatform {
    /// Камера, которая пишет каждое обращение в журнал прогона.
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl CameraPlatform for DesktopCameraPlatform {
    fn backend_parts(self: Box<Self>, _request: CameraPlatformRequest<'_>) -> CameraPlatformParts {
        // Потоки кадров сборки остаются без производителя: камеры, которая их наполняла бы, нет.
        let journal = self.journal.clone();
        let factory: BackendFactory = Box::new(move |_events| {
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
        });
        CameraPlatformParts {
            factory,
            diagnostics: Arc::new(BackendDiagnostics::new(BACKEND_DIAGNOSTICS_CAPACITY)),
            // Проба чтения кадра процессором: кадров нет, проба не взводится.
            cpu_access_probe: CpuAccessProbe::disarmed(),
            dual_camera: DualCameraSupport::Absent,
            scene: SceneCameraSupport::Absent,
        }
    }
}

/// Фабрика импортёра для рендера настольной сборки в `sim-07`.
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
