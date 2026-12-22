//! Служба видеозаписи приложения (контракт W1 «экран ↔ рекордер»).
//!
//! Узлы:
//! * [`service`] — долгоживущий владелец рекордера и рабочего потока `fasticamera-video-control`; переживает
//!   переустановку экрана, при выключении сохраняет активную запись и ждёт поток ограниченное время;
//! * [`port`] — подключение одного экрана: номер команды сразу, исходы и снимки — потом;
//! * [`shared`] — общее состояние под одной блокировкой: неограниченная очередь команд, слоты контекста и
//!   присутствия, упорядоченные события, последний снимок с водяным знаком;
//! * [`worker`] — цикл потока, [`driver`] — исполнение команд над `ProductVideoRecorder`;
//! * `live_orientation` — пересылка поворота телефона взведённому превью без перевзвода;
//! * `screen_link` — подключён ли экран и льготный срок переустановки; `shutdown_policy` — какие команды служба
//!   отклоняет при выключении;
//! * [`storage_watch`] — когда опрашивать носитель в простое; [`config`] — ритм и присутствие приложения.

pub mod arm_requests;
pub mod config;
pub mod driver;
mod live_orientation;
pub mod port;
mod preview;
mod screen_link;
pub mod service;
pub mod shared;
mod shutdown_policy;
mod storage_watch;
mod worker;

pub use config::{AppPresence, VideoControlTiming};
pub use driver::VideoRecorderDriver;
pub use port::VideoControlPort;
#[cfg(not(target_os = "android"))]
pub(crate) use service::VideoStateProbe;
pub use service::{VideoControlService, VideoControlShutdown, VideoControlSpawnError};
pub use shared::{PreviewHold, VideoControlHealth};
