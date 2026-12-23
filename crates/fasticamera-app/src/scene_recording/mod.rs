//! Запись RAW-сцены на телефоне (sim-04): тумблер «RAW Scene» в настройках отладки превращает кнопку записи в
//! съёмку сцены вместо видео.
//!
//! Сцена — это несжатые сырые кадры датчика, полный ответ камеры, описания камер, датчики, сырой звук, снимки
//! конфигурации, белое и журнал, сложенные в каталог сцены (формат `raw_series::scene`). Видеофайла и кодера нет.
//! Перед первым кадром сцены идёт разгон (FR85), а рендер сбрасывает память алгоритмов на границе (E98, E99, FR87).
//!
//! # Кто чем владеет
//! * [`SceneRecordingService`] — единственная точка входа драйвера видео; владеет идущей сценой и каталогом.
//! * `start` — порядок старта и откат; `running` — идущая сцена и её закрытие (порядок E85).
//! * [`ScenePlatform`] — порты платформы (потоки, датчики, звук, копия ответа, конфиг, белое): Android-реализации
//!   подключает сборка приложения, в тестах — подделки из `test_support`.
//! * `warm_up` — правило и вычисление длины разгона (чистый модуль): служба считает её на старте каждой сцены.
//! * [`SceneRenderLink`] — граница с рендером (команды и ответы).
//! * [`SceneCatalog`] / [`SceneCleaner`] — каталог сцен на накопителе и очистка закрытых.
//!
//! # Инварианты
//! * Любой конец (штатный, отказ старта, потеря рекордера) возвращает всё, что сцена брала: потребителей очереди,
//!   микрофон, копию ответа, журнал и пометку «идёт» в каталоге.
//! * Оборванная сцена (приложение убили) никогда не удаляется приложением.
//! * Сцена не меняет политику нагрева и не знает о видеокодере.

mod catalog;
mod closing_report;
mod config;
mod facts;
mod naming;
mod ports;
mod reference_frames;
mod refusal;
mod render_link;
mod resources;
mod running;
mod service;
mod shelf;
mod start;
mod start_parts;
mod stopwatch;
mod warm_up;
mod white;

pub use catalog::{ActiveScene, CatalogError, ClearScenesOutcome, SceneCatalog, SceneCleaner};
pub use closing_report::{RecorderClosing, SceneClosingLog, SceneClosingReport, SummaryOutcome};
pub use config::{RawSceneConfigError, RawSceneSection, WarmUpSection};
pub use facts::{end_reason_of, facts_of, useful_capacity_us};
pub use ports::{
    AudioCapture, AudioStartOutcome, FrameBudget, FullResultCopyPort, SceneAudioSource, SceneConfigSource,
    SceneDenoiseMemorySource, ScenePlatform, SceneSensorSource, SceneStreamSource, SceneWhiteSource, SensorsRefusal,
    StreamAvailability, StreamHandoverRefusal,
};
pub use reference_frames::{reference_frame_info, reference_key};
pub use refusal::StartRefusal;
pub use render_link::{BoundaryAnswer, BoundaryTicket, RenderLinkError, RenderStatusLink, SceneRenderLink};
pub use running::{RunningScene, SceneClosure, ScenePoll};
pub use service::{SceneEnd, SceneRecordingService, SceneRecordingWiring};
pub use start::{SceneStartRequest, SecondCamera};
pub use warm_up::{DenoiseMemory, SceneFrameRate, WarmUpError, WarmUpPlan, WarmUpReason, WarmUpRule};
pub use white::{CameraWhiteSource, NoCameraWhiteSource, SceneWhite};
