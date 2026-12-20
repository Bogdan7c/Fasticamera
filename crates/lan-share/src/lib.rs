//! `lan-share` — сервер раздачи по домашней сети (план flight-recorder, сессия sim-04b).
//!
//! HTTP/1.1 на одном `std`, без асинхронной среды и без внешних сетевых библиотек. Что внутри:
//!
//! - сервер ([`LanShareServer`]): приём соединений, предел их числа, сроки молчания,
//!   ограниченная по времени остановка, счётчики;
//! - шов служб ([`LanService`], [`BodySource`]): новая возможность (живой поток RAW, обработанная
//!   картинка, веб-камера) добавляется службой рядом, сервер не переписывается;
//! - служба сцен ([`SceneFilesService`]) над портом полки ([`SceneShelf`]) и проба скорости
//!   ([`ThroughputProbeService`]).
//!
//! Полный протокол для людей и для стороны ПК — `PROTOCOL.md` рядом с этим файлом.
//! Crate не зависит от других crate-ов проекта и ничего не знает о путях сцен: полку даёт приложение.

mod body;
mod config;
mod connection;
mod context;
mod delivery;
mod error;
mod error_code;
mod file_body;
mod gate_wait;
mod head_reader;
mod names;
mod peer;
mod percent;
mod probe_service;
mod protocol;
mod range;
mod recording_gate;
mod registry;
mod reply;
mod request;
mod request_parse;
mod response_head;
mod scene_service;
mod scene_wire;
mod server;
mod service;
mod shelf;
mod shelf_errors;
mod stats;
mod status;
mod stop_signal;

pub use body::{BodySource, MemoryBody, SendStep, StepBudget};
pub use config::{
    DEFAULT_CLOSE_LINGER, DEFAULT_GATE_POLL, DEFAULT_IDLE_TIMEOUT, DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_REQUEST_BYTES,
    DEFAULT_PORT, DEFAULT_REQUEST_HEAD_TIMEOUT, DEFAULT_SEND_STALL_TIMEOUT, DEFAULT_SEND_STEP_BYTES,
    DEFAULT_STOP_DEADLINE, LanShareConfig,
};
pub use error::StartError;
pub use error_code::ErrorCode;
pub use file_body::FileBody;
pub use peer::{PeerPolicy, is_private_network_address};
pub use probe_service::{DEFAULT_PROBE_BLOCK_BYTES, ThroughputProbeService};
pub use protocol::{PROTOCOL_VERSION, SERVICE_NAME};
pub use range::{RangeOutcome, RangeRequest};
pub use reply::{BodyLength, ConnectionAfterReply, Reply};
pub use request::{Method, Request};
pub use scene_service::{SceneFilesService, ShareIdentity};
pub use server::LanShareServer;
pub use service::LanService;
pub use shelf::{
    OpenFileError, RemoveSceneError, RemovedScene, SceneShelf, ShelfError, ShelfFile, ShelfFileEntry, ShelfReadiness,
    ShelfScene, ShelfSceneState,
};
pub use stats::ShareStats;
pub use status::Status;
