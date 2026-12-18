//! Почему сцену начать не удалось. Каждая причина названа отдельно: экран показывает баннер «сцена не началась», а
//! человек и журнал получают точные слова (ничего не теряется молча).

use raw_series::scene::SceneStream;
use raw_series_recorder::{GateError, PrepareRefusal};
use thiserror::Error;

use super::catalog::CatalogError;
use super::ports::{SensorsRefusal, StreamAvailability, StreamHandoverRefusal};
use super::render_link::RenderLinkError;
use super::warm_up::WarmUpError;

/// Старт сцены отклонён или сорвался; всё начатое откатано (журнал закрыт, каталог убран, копия ответа выключена).
#[derive(Debug, Error)]
pub enum StartRefusal {
    #[error("сцена уже идёт")]
    AlreadyRunning,
    #[error("каталог сцен не настроен (raw_scene.directory)")]
    NoDirectory,
    #[error("поток камеры {stream:?} не готов к сцене: {availability:?}")]
    StreamNotReady {
        stream: SceneStream,
        availability: StreamAvailability,
    },
    #[error("частота кадров основного потока неизвестна: длину разгона не вычислить")]
    FrameRateUnknown,
    #[error("длина разгона не вычислена: {0}")]
    WarmUp(#[from] WarmUpError),
    #[error("имя сцены не годится: {0}")]
    SceneName(String),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("белое недоступно: камеры нет, а сцена без белого воспроизвелась бы с другим белым")]
    WhiteUnavailable,
    #[error("белое не записалось в JSON: {0}")]
    WhiteEncoding(String),
    #[error("датчики сцены не открылись: {0}")]
    Sensors(#[from] SensorsRefusal),
    #[error("вход потока {stream:?} не отдан: {reason}")]
    StreamHandover {
        stream: SceneStream,
        reason: StreamHandoverRefusal,
    },
    #[error("рекордер сцены отказал: {0}")]
    Recorder(#[from] PrepareRefusal),
    #[error("связь с рендером: {0}")]
    RenderLink(#[from] RenderLinkError),
    #[error("рендер отказал в границе сцены: {why}")]
    BoundaryRefused { why: String },
    #[error("рендер не ответил на границу сцены за {waited_ms} мс")]
    BoundaryNoAnswer { waited_ms: u64 },
    #[error("рекордер не принял границу сцены: {0}")]
    Gate(GateError),
    #[error("граница сцены не встала за {attempts} попыток")]
    BoundaryAttemptsExhausted { attempts: u32 },
}
