//! Что платформа обязана дать приложению (sim-06): один именованный набор частей.
//!
//! Приложение одно на все платформы (FR48, FR78): тот же движок камеры, рендер, шейдеры, экран, настройки и снимки.
//! Платформа даёт только то, что от неё действительно зависит:
//!
//! | Часть | Android | ПК (тест; позже порт, `sim-07`/`sim-08`) |
//! |---|---|---|
//! | Оболочка: события и службы | `android-shell` (JNI, NDK) | подставные службы |
//! | Показ: Vulkan-бэкенд на своей поверхности, диагностика GPU | окно Android, импорт `AHardwareBuffer` | безэкранная поверхность, свой импорт кадров |
//! | Камера: фабрика бэкенда по потокам кадров | Camera2 NDK, вторая камера для Dual-Cam | подставная камера |
//! | Подсказки производительности (необязательно) | ADPF | нет |
//! | Вывод сценариев | logcat | сбор в тесте |
//! | Часы (порт времени, `sim-09`) | настоящие часы устройства | настоящие или часы сцены (пауза, замедление) |
//!
//! Части вызываются В ТЕХ ЖЕ ТОЧКАХ запуска, что до общей сборки: оболочка ставится после настроек, вида картинки и
//! тепловой политики; бэкенд показа строится, когда рендер получил свои потоки и ящики связи; камера — после рендера.
//! Поэтому оболочка, показ и камера — поставщики (их зовёт сборка), а не готовые значения: собери платформа их
//! заранее, порядок запуска на телефоне сдвинулся бы.
//!
//! Обязательные части — поля без `Option`: собрать набор без них нельзя. Отказ обязательной части во время сборки
//! (оболочка не встала) — [`AssemblyError`](super::AssemblyError) с причиной. Необязательные части — именованные
//! перечисления (`DualCameraSupport`, `SceneCameraSupport`, `PerformanceHintSupport`): «нет» означает «работаем как
//! сегодня без этой возможности», а не ошибку.

use std::sync::Arc;

use android_shell::config::ShellConfig;
use camera_android::CpuAccessProbe;
use camera_contract::lens_shading::LensShadingCalibrations;
use camera_contract::raw_metadata::CameraDescriptionSource;
use camera_core::backend::BackendFactory;
use camera_core::white::WhiteStart;
use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::validation::ValidationMode;
use raw_frame_stream::{RawFrameProducer, ViewfinderFrames};
use render_loop::viewfinder::WhiteLinks;
use render_loop::vulkan_backend::{VulkanBackendConfig, VulkanDisplayBackend};
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::event_queue::ShellEventReceiver;
use shell_contract::motion::GyroRequest;
use shell_contract::performance_hint::PerformanceHintService;
use shell_contract::power::{BatterySampleSource, BatteryStateSource};
use shell_contract::raw_sensor::SceneSensorSource;
use shell_contract::still_media::{HeifEncoderService, JpegCompressor, MediaStoreService, ShutterSoundService};
use shell_contract::text_input::TextInputService;
use shell_contract::time_source::SharedTimeSource;

use super::error::ShellInstallFailure;
use crate::camera_config::CameraConfig;
use crate::camera_service::BackendDiagnosticsSource;
use crate::gpu_services::GpuDiagnostics;
use crate::saturation_bench::services::SaturationGpu;
use crate::scenario::observing::{ScenarioOutput, ShellServices};
use crate::scene_recording::FullResultCopyPort;
use crate::still_runtime::OrphanSweepSource;

/// Всё, что платформа даёт приложению. Собирается платформой, отдаётся в [`assemble_app`](super::assemble_app).
pub struct PlatformParts {
    /// Оболочка: ставится сборкой в своей точке запуска и отдаёт события и службы.
    pub shell: Box<dyn ShellPlatform>,
    /// Показ: Vulkan-бэкенд на поверхности платформы и разовые проверки видеокарты.
    pub display: Box<dyn DisplayPlatform>,
    /// Камера: фабрика бэкенда по потокам кадров, которые создала сборка.
    pub camera: Box<dyn CameraPlatform>,
    /// Подсказки производительности потоку рендера.
    pub performance_hints: PerformanceHintSupport,
    /// Куда наблюдающие сценарии пишут строки стадий и итог.
    pub scenario_output: Box<dyn ScenarioOutput + Send>,
    /// Часы приложения: один экземпляр на камеру, рендер, запись, снимки, сцену, маршрутизатор и журнал. Все сроки
    /// и метки приложения читаются у него; на настоящих часах остаются только замеры и ожидания ОС и видеокарты.
    /// Поле обязательное: собрать приложение «забыв часы» нельзя.
    pub time: SharedTimeSource,
}

/// Оболочка платформы: окно, касания, датчики, кодер, хранилище, системные диалоги.
pub trait ShellPlatform {
    /// Ставит оболочку. Сборка зовёт это ровно один раз, после настроек, вида картинки и тепловой политики
    /// (`config` — секция оболочки конфига С НАЛОЖЕННЫМИ настройками пользователя). Отказ — сборки нет.
    fn install(self: Box<Self>, config: &ShellConfig) -> Result<InstalledShell, ShellInstallFailure>;
}

/// Поставленная оболочка: очередь событий и службы под нейтральными трейтами.
pub struct InstalledShell {
    /// События оболочки: поверхность, касания, жизненный цикл, тепло. Читает их только маршрутизатор.
    pub events: ShellEventReceiver,
    /// Службы для маршрутизатора и сценариев. Из них же сборка берёт такт экрана (`vsync`) и команды оболочки
    /// (`commands`) для рендера, датчик движения (`motion`) для гироскопа и тепло (`thermal`) для сцены.
    pub services: ShellServices,
    /// Источники для журнала питания «чёрного ящика».
    pub power_journal: PowerJournalSources,
    /// Системный диалог ввода текста (имя пресета вида).
    pub text_input: Arc<dyn TextInputService>,
    /// Запрос гироскопа по умолчанию (частота и глубина истории) — из конфига оболочки.
    pub default_gyro_request: GyroRequest,
    /// Что оболочка даёт RAW-сцене.
    pub scene: SceneShellPorts,
    /// Что оболочка даёт службе снимков.
    pub still: StillShellPorts,
}

/// Источники журнала питания: состояние батареи и одно чтение тока «сейчас» (без заявки на датчик).
pub struct PowerJournalSources {
    pub battery_state: Arc<dyn BatteryStateSource>,
    pub battery_samples: Arc<dyn BatterySampleSource>,
}

/// Что оболочка даёт RAW-сцене (sim-04): сырые датчики и захват звука.
pub struct SceneShellPorts {
    pub sensors: Arc<dyn SceneSensorSource>,
    /// Захват звука сцены. Свой экземпляр, не тот, что у видеозаписи (`ShellServices::audio_capture`).
    /// `None` — платформа не пишет звук: сцена идёт без него.
    pub audio_capture: Option<Arc<dyn AudioCaptureService>>,
}

/// Что оболочка даёт службе снимков.
///
/// Хранилище — СВОЙ экземпляр, не тот, что у фото во время записи (`ShellServices::video_still`): на Android у
/// каждого экземпляра свой реестр черновиков, и до общей сборки их было два. Общая сборка этого не меняет.
pub struct StillShellPorts {
    pub store: Arc<dyn MediaStoreService>,
    pub heif: Arc<dyn HeifEncoderService>,
    pub jpeg: Arc<dyn JpegCompressor>,
    pub shutter_sound: Arc<dyn ShutterSoundService>,
    /// Итог уборки черновиков прошлого процесса.
    pub orphan_sweep: Arc<dyn OrphanSweepSource>,
}

/// Показ платформы: на чём рисуется видоискатель и как кадр камеры попадает в Vulkan.
pub trait DisplayPlatform {
    /// Поднимает Vulkan-бэкенд показа камеры: поверхность и импорт кадров — платформы, всё остальное (цепочка
    /// `with_*` рендера) сборка навешивает сама. Отказ — не ошибка сборки: рендер станет недоступным с этой причиной.
    fn open_camera_preview(
        &self,
        config: VulkanBackendConfig,
        frames: ViewfinderFrames,
        white: WhiteLinks,
    ) -> Result<VulkanDisplayBackend, GpuInitError>;

    /// Разовые проверки видеокарты и стенд насыщения: один набор на приложение, свой долгоживущий контекст GPU.
    fn gpu_diagnostics(&self, validation: ValidationMode) -> GpuDiagnosticsParts;
}

/// Диагностика видеокарты: разовые проверки и исполнитель стенда насыщения (на Android — один объект под двумя ролями).
pub struct GpuDiagnosticsParts {
    pub checks: Arc<dyn GpuDiagnostics>,
    pub saturation: Arc<dyn SaturationGpu>,
}

/// Камера платформы.
pub trait CameraPlatform {
    /// Отдаёт части бэкенда камеры. Зовётся один раз, после старта рендера; сам бэкенд создаётся фабрикой уже на
    /// потоке камеры.
    fn backend_parts(self: Box<Self>, request: CameraPlatformRequest<'_>) -> CameraPlatformParts;
}

/// С чем сборка просит камеру: конфиг, калибровка и производители двух потоков кадров, которые сборка уже создала.
pub struct CameraPlatformRequest<'request> {
    pub config: &'request CameraConfig,
    pub lens_shading: LensShadingCalibrations,
    /// Основной поток: задние и одиночные камеры.
    pub primary_frames: RawFrameProducer,
    /// Вторичный поток: фронтальная камера Dual-Cam. Платформа без второй камеры его не берёт и отвечает
    /// `DualCameraSupport::Absent`.
    pub secondary_frames: RawFrameProducer,
    /// Часы приложения: тот же экземпляр, что у рендера. Моменты спаривания кадра с результатом, которые бэкенд
    /// отдаёт потоку кадров, обязаны быть с одной шкалы с моментами их проверки рендером.
    pub time: SharedTimeSource,
}

/// Части бэкенда камеры.
pub struct CameraPlatformParts {
    /// Фабрика бэкенда: вызывается один раз на потоке камеры.
    pub factory: BackendFactory,
    pub diagnostics: Arc<dyn BackendDiagnosticsSource>,
    /// Проба чтения кадра процессором (сценарий `raw-stream-cpu-probe`); общая для обоих потоков.
    pub cpu_access_probe: CpuAccessProbe,
    pub dual_camera: DualCameraSupport,
    pub scene: SceneCameraSupport,
    /// Открыта камера вместе с приложением или шла до него (повтор записанной сцены): от этого зависит, открывать
    /// белую или продолжать.
    pub white_start: WhiteStart,
}

/// Есть ли вторая одновременная камера (Dual-Cam).
pub enum DualCameraSupport {
    /// Камера пишет вторичный поток: сервис камеры наблюдает за ним.
    Wired,
    /// Второй камеры нет: сервис камеры без вторичного потока, режимы двух камер недоступны.
    Absent,
}

/// Что камера даёт RAW-сцене.
pub enum SceneCameraSupport {
    Available(SceneCameraPorts),
    /// Камера не умеет то, что нужно сцене: запись сцен выключена, даже если каталог сцен задан.
    Absent,
}

/// Части камеры для RAW-сцены: копия полного ответа камеры и описания камер.
pub struct SceneCameraPorts {
    pub full_result_copy: Arc<dyn FullResultCopyPort>,
    pub descriptions: Arc<dyn CameraDescriptionSource>,
}

/// Подсказки производительности потоку рендера (ADPF на Android).
pub enum PerformanceHintSupport {
    Platform(Arc<dyn PerformanceHintService>),
    /// Подсказок нет: поток рендера работает без них, как на телефоне с выключенным ADPF.
    Absent,
}
