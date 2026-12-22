//! Слой Camera2 NDK (только Android): RAII-владельцы объектов NDK, колбэки и сам бэкенд.
//!
//! Модули:
//! * `callbacks` и `reader_callback` — единственные места с `extern "C"` (guardrail
//!   `camera-ffi-callbacks-only-in-safety-modules`);
//! * `manager`, `device`, `session`, `outputs`, `request`, `raw_reader`, `companion` (вспомогательный
//!   поток 3A), `availability` — владельцы объектов NDK;
//! * `cpu_frame_read` — чтение буфера кадра процессором (сборка REC), без `extern "C"`;
//! * `producer_frame` — кадр потока (`AImage`) и его возврат камере с fence-ом;
//! * `standby_slot` — ячейки тёплых камер (13b); `backend/standby_api` — их `StandbyCamera` и обмен ролей;
//! * `backend` — `AndroidCameraBackend`.
//!
//! Весь `unsafe` здесь сопровождён `// SAFETY:`; решения (какой рычаг, какие записи, какой отказ)
//! принимает нейтральный код crate-а и проверяет тестами на ПК.

mod availability;
mod backend;
mod callbacks;
mod companion;
mod cpu_frame_read;
mod description_source;
mod device;
mod full_result_copy;
mod manager;
mod outputs;
mod producer_frame;
mod raw_reader;
mod reader_callback;
mod request;
mod session;
mod standby_slot;

use std::sync::Arc;

use camera_core::backend::{BackendEventSink, BackendFactory};

use raw_frame_stream::RawFrameProducer;
use shell_contract::time_source::SharedTimeSource;

use crate::config::AndroidCameraConfig;
use crate::cpu_access_probe::CpuAccessProbe;
use crate::diagnostics::BackendDiagnostics;
use crate::full_result::FullResultCopySwitch;
use camera_contract::lens_shading::LensShadingCalibrations;

pub use backend::{AndroidCameraBackend, BackendSwitches, FrameIntake};
pub use cpu_frame_read::{CpuFrameMapping, CpuFrameRead};
pub use description_source::AndroidCameraDescriptionSource;

/// Фабрика бэкенда и ручка диагностики, которую приложение может читать снимком.
pub struct AndroidBackendParts {
    /// Фабрика для потока камеры (`camera_core`): вызывается один раз на этом потоке.
    pub factory: BackendFactory,
    /// Общая диагностика бэкенда (счётчики reader-ов, вендорские теги, отказы).
    pub diagnostics: Arc<BackendDiagnostics>,
    /// Рубильник отладочной пробы CPU-доступа (по умолчанию выключена). Включать до
    /// `configure_session`: reader создаётся с usage `CPU_READ_RARELY` только при включённой пробе.
    pub cpu_access_probe: CpuAccessProbe,
    /// Переключатель копии полного ответа камеры (по умолчанию выключен). Приложение включает его только на
    /// время записи сцены; выключенный — ни одной лишней операции на потоке колбэков (E97).
    pub full_result_copy: FullResultCopySwitch,
    /// Полное описание камеры по требованию (характеристики целиком одной каплей) — для записи сцены.
    pub description_source: Arc<AndroidCameraDescriptionSource>,
}

/// Строит фабрику бэкенда на Camera2 NDK. Менеджер Camera2 создаётся **на потоке камеры**, внутри
/// вызова фабрики; неверный конфиг приводит к ошибке фабрики, а не к панике.
///
/// `lens_shading` — наши калибровки виньетирования камер устройства (из профиля устройства, не из конфига Kotlin).
/// `producer` — вход потока кадров (`RawFrameStream::producer()`): через него камера отдаёт
/// кадры в лизинг и сообщает результаты запросов.
/// `time` — часы приложения (на телефоне настоящие): тот же экземпляр, что у рендера.
pub fn backend_factory(
    config: AndroidCameraConfig,
    lens_shading: LensShadingCalibrations,
    producer: RawFrameProducer,
    time: SharedTimeSource,
) -> AndroidBackendParts {
    backend_factory_with_secondary(config, lens_shading, producer, None, time)
}

/// Строит фабрику бэкенда с дополнительным потоком кадров для вторичной камеры (`Dual-Cam`).
pub fn backend_factory_with_secondary(
    config: AndroidCameraConfig,
    lens_shading: LensShadingCalibrations,
    producer: RawFrameProducer,
    secondary_producer: Option<RawFrameProducer>,
    time: SharedTimeSource,
) -> AndroidBackendParts {
    let diagnostics = Arc::new(BackendDiagnostics::new(config.failure_history_capacity));
    let backend_diagnostics = Arc::clone(&diagnostics);
    let cpu_access_probe = CpuAccessProbe::disarmed();
    let backend_probe = cpu_access_probe.clone();
    let full_result_copy = FullResultCopySwitch::new();
    let backend_full_result_copy = full_result_copy.clone();
    let description_source = Arc::new(AndroidCameraDescriptionSource::new(Arc::clone(&diagnostics)));
    let factory: BackendFactory = Box::new(move |events: BackendEventSink| {
        let backend = AndroidCameraBackend::new(
            config,
            lens_shading,
            events,
            backend_diagnostics,
            FrameIntake {
                producer,
                secondary_producer,
                time,
            },
            BackendSwitches {
                cpu_probe: backend_probe,
                full_result_copy: backend_full_result_copy,
            },
        )?;
        Ok(Box::new(backend) as Box<dyn camera_core::backend::CameraBackend>)
    });
    AndroidBackendParts {
        factory,
        diagnostics,
        cpu_access_probe,
        full_result_copy,
        description_source,
    }
}
